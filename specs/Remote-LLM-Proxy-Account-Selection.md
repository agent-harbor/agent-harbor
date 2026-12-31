# Remote LLM Proxy: Account Selection, Affinity and Repository Policy

> Part of the [Remote LLM Proxy](Remote-LLM-Proxy.md) specification: which
> proxy-host account a capture session gets, how it keeps it, how it rolls
> over on a limit, and how a session's repository LLM policy holds on the
> proxy host.

_Serves:_ [RLP-REQ1](Remote-LLM-Proxy.md#rlp-req1-every-agent-ah-launches-is-covered)
(account selection and rollover through the proxy, gap G1),
[RLP-REQ6](Remote-LLM-Proxy.md#rlp-req6-sessions-under-a-repository-llm-policy-are-served-in-remote-mode)
(gap G12), and on the proxy host's accounts `RAR-REQ1`-`RAR-REQ4`,
`RAR-REQ6` and `RAR-REQ8`
([Credentials-Management.md § Requirements](Credentials-Management.md#requirements-rar-req1rar-req8)).

_Implementation status:_ ✓ proxy-side selection, durable session affinity,
the portable policy and its enforcement, runtime switching and wait-out in
`serve-remote`, and the device side of `ah agent start` (decisions Q33-Q38),
and the roll-over past every limited account (Q94).
✓ A wait-out the agent's hold cannot serve switches to a permitted
alternate, and every `429` passed on is counted by cause (Q114).
☐ With no permitted alternate, the device's daemon parks the session
until the reset on the proxy's `park` intent
([issue](../issues/2026-11-30-rar-areq8s-park-until-reset-is-delivered-neither-in-remote-mode-nor-for-daemon-executed-tasks-while-its-sections-are-marked-implemented.org)).
✓ Account health (Q95): a `401` marks an account unhealthy only when it
persists or a second channel confirms it; in `serve-remote` and in the
device's local switcher ([§ Local mode](#local-mode)); the second channel itself is a
pluggable hook with no provider implementation yet
([§ Account health](#account-health)).
🚧 Device-side recording is limited to launches that open their own capture
session (a recorded launch joins the recorder's session and records no
account on the device; the proxy's own affinity record still holds).

The selection policy itself is the one local launches use
([Credentials-Management.md § Multi-Account Selection Policy](Credentials-Management.md#multi-account-selection-policy)):
this file says what the proxy host feeds it and what it does with the answer.

## The capture-session request

`POST /.well-known/agent-harbor/capture-sessions`
([LLM-Request-Capture.md](LLM-Request-Capture.md#remote-proxy-service-llm-api-proxy-serve-remote))
takes, besides `ah_session_id` and `agent`:

| Field                      | Meaning                                                                                                                                                                                                                                                                                                        |
| -------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `account`                  | `--account`: an account of the proxy host's registry. Optional                                                                                                                                                                                                                                                 |
| `associated_account`       | The session's persisted `associated_account` on the device (a fork child's inherited one, a resumed or migrated session's). Optional, a hint                                                                                                                                                                   |
| `llm_policy`               | The session's effective repository LLM policy in portable form ([§ The portable policy](#the-portable-policy)). Optional: absent means no policy                                                                                                                                                               |
| `forked_from`              | The parent's AH session id when the session is a fork child (a process fork, an in-place `--btw` fork, an ACP `session/fork`). Optional                                                                                                                                                                        |
| `continues_native_session` | The agent's own conversation id that the launch continues, read from the operator's passthrough arguments: Claude Code's `--resume <id>` (with or without `--fork-session`), Codex's `resume <id>` / `fork <id>` (also under `exec`). Optional; a UUID, else the request is refused as invalid (decision Q119) |

The `201` answer names the bound `account` (always set now) and its
`selection_reason`: `named`, `session_affinity`, `native_session_affinity`,
`associated_account`, `only_account`, `policy`, `load_fallback`, or one of the
reasoned overrides of an interactive opening, `five_hour_override` and
`weekly_override` (the gate of that window refused every candidate) and
`cap_override` (every candidate was at its concurrency bound,
[§ Which account a session gets](#which-account-a-session-gets) step 5). The
body limit is 64 KiB.

A request may also carry `manager_feed`, the Manager proxy-fed baseline's
feed spec for the session
([Active-Proxy.md § Journal-feed turns](Active-Proxy.md#journal-feed-turns-manager-proxy-fed-baseline)):
the proxy's interception of the session then answers a baseline's
journal-feed turns. Its `state_dir` names a path on the device and is
ignored; a spec that does not validate is refused as an invalid request. A
proxy host older than the feed stage refuses `manager_feed` as an unknown
field. Unlike `continues_native_session` (below), the device must not open the
session again without it: a baseline whose proxy does not answer its feed
turns would send them to the model, so that refusal fails the launch.

A proxy host older than decision Q119 refuses `continues_native_session` as
an unknown field (`400 remote_proxy_invalid_capture_session_request`). The
device then opens the session once more without it, logs that the proxy
cannot keep the conversation's account, and launches on the account that
opening selects: an older proxy costs the continuation its prompt cache, not
its launch.

🚧 Proposed, with the reserve and admission stages of step 4 below: the request gains the optional
`model` (a model id), `launch_class` (`interactive`, the default, or a scheduled or automated
class), `deferral_age_ms` and `burn_hint` (`burn_p90`, `total_p90`, `model_version`), and the
answer may add `selection_warning` and `selection_model`. The request type rejects unknown fields
today, so a device sends them only to a proxy host that advertises them. A non-interactive
opening that nothing admits is answered `409 remote_proxy_admission_deferred` with
`retry_after_ms` and `cause`. The whole design is in
[Credentials-Management.md § Placement](Credentials-Management.md#mas-placement).

🚧 Proposed, with the entitlement gate of `MAS-REQ6`: the request may also carry `entitlement_aware`
(a boolean), and the host advertises the capability `entitlement` next to the fields above. The answer
may add `selection_excluded` (a list of `{account, reason}`, reasons from the fixed vocabulary of
[Credentials-Management.md § Entitlement gating](Credentials-Management.md#mas-entitlement)); an
opening that no entitled account can serve is answered `409 remote_proxy_entitlement_unsatisfied`
with its listing only to an `entitlement_aware` device; what an older device receives is in
[Credentials-Management.md § Entitlement gating](Credentials-Management.md#mas-entitlement). A host that does not advertise the capability does not gate.

## Which account a session gets

Serves: RLP-REQ1, RAR-REQ4, RAR-REQ6.

> ✓ **Approved and implemented 2026-10-27** (Q86 of
> [Vault-Account-Credentials-Operations.md](Vault-Account-Credentials-Operations.md#selection-and-limits-per-account-q86),
> [§ Implementation (phase 3)](Vault-Account-Credentials-Operations.md#implementation-phase-3)):
> when an account has credentials on several devices, selection also reads
> the merged limits of the other devices (the limit view the custodian's sync
> writes for the proxy: account-wide plan windows are reconciled symmetrically
> per `(window_kind, "")` between the proxy's limit book and the limit view so
> the strictly later observation wins — a limited window with a future reset
> excludes the account in selection, in the switch's alternates and in the
> wait-out's earliest release, and a strictly newer non-limiting reading from
> either source clears a stale hold on that window), live load counts the
> sessions every device reports for the account (while the view is fresh), and
> switching and wait-out never treat another credential of the same account as
> an alternate: the candidates are accounts. Affinity stays to the account.
> Not yet: a workstation's own `load` reports.

In order; the first that applies wins:

1. **A named account** (`account`). It must exist in the proxy host's
   registry for the agent (`remote_proxy_account_not_found`) and be
   permitted by the policy (`disjoint-repository-llm-policy`). It is
   resolved as before (inactive, encrypted, rotating and unsupported
   credentials keep their codes) and is **never switched** at runtime: the
   caller chose it, as `resolve_account` treats `--account` locally.
2. **The proxy's own affinity record** for `(agent, ah_session_id)`
   ([§ Affinity](#affinity)), when that account is still an active,
   permitted, servable account of the agent, and is not one the limit book
   holds as limited while another permitted account is not (decision Q98:
   affinity is a preference, never a reason to start on a spent account;
   such an account then ranks with the limited ones after step 4).
   After it, for a request that names `continues_native_session`, **the
   proxy's conversation record** for `(agent, conversation id)`
   ([§ Affinity](#affinity), decision Q119), under the same conditions
   (`native_session_affinity`). After that, for a request that names
   `forked_from`, **the parent's affinity record** for `(agent, forked_from)`,
   under the same conditions (`session_affinity`).
3. **The device's `associated_account` hint**, under the same conditions.

   A hint of steps 2 and 3 starts a **new** session on its account, except
   the affinity record of an AH session that still has a capture session live
   on that account (open and used within the last 30 minutes: a relay that
   reopens it, crash restore, `switch-os`), which continues that session
   rather than starting one (the new capture session still counts as live
   load while it is used). Only the opening AH session's own record continues
   a session: the parent's record that a fork child names in `forked_from`
   starts a new session on its account, however live the parent is. This is
   a deliberate tightening the operator sees: a fork of a parent whose
   account is at its bound, or refused by the 5-hour or weekly gate, does not
   continue on the parent's account, but spills to the scored selection and
   starts without the parent's prompt cache, and as step 4's live window
   lengthens (MAS-REQ10) such spills grow more frequent. A device or proxy
   older than `forked_from` degrades to the behaviour before it, with no
   error: an older device sends no `forked_from` (its fork is answered by the
   device hint), and an older proxy refuses the field as unknown, so the
   device opens once more without it, as for `continues_native_session`. A hint
   that starts a new session is honoured only when its
   account is below its concurrency bound (the bound of
   [Credentials-Management.md § Five-hour admission](Credentials-Management.md#mas-admission),
   "Every binding path": the configured `max-concurrent-per-account` while the
   account's gate decides, the smaller of it and 2 while the gate is
   `Unavailable`) and the admission stage of step 4 did not refuse it (5-hour
   or weekly; `MAS-INV2`, `MAS-INV32`); otherwise the opening spills to the
   scored selection. The continuing affinity is honoured at any load and
   whatever the gate says (`MAS-INV5`).

4. **Scored selection** over the proxy host's accounts of the agent:
   - candidates are the `active`, unencrypted accounts, filtered by the
     policy (`filter_candidates_by_repo_policy`) and without the accounts
     the limit book holds as limited ([§ Telemetry](#telemetry-and-health));
   - each candidate's `concurrent_sessions` is its **live load**: the open
     capture sessions of every device bound to it whose last inference
     request is less than 3 hours old, or, with no inference request yet,
     issued less than 30 minutes ago (proposed), the session being opened
     excluded ([Credentials-Management.md `MAS-REQ10`](Credentials-Management.md#added-requirement-live-load-counts-a-session-until-3-hours-after-its-last-inference-mas-req10-statusapproved),
     the operator's decision of 2026-12-01; until EWS14 ships, any request
     within the last 30 minutes counts). Unnamed openings are
     serialized from their selection to their issue, and every move of a
     live session (a runtime switch's choice of alternate and its re-bind, a
     lost-account move, an operator switch) takes the same turn, so
     concurrent openings and moves count each other and neither the cap nor
     the alternates' admission is overrun under concurrency on this host.
     Across the proxy hosts and devices that hold one account, the
     account's admission owner, where one exists, serializes the openings
     in the same way (🚧 proposed, MRP8); where none exists, each site
     admits from its own snapshot with the margin or share of
     [Credentials-Management.md § Placement](Credentials-Management.md#mas-placement)
     (`OD-13`);
   - `select_assignments` ranks them (`SelectionStrategy::Auto`): the hard
     per-account cap `[credentials.selection] max-concurrent-per-account`
     of the proxy host's configuration (default 2, as locally), the
     registry's health back-off (`next_verify_after`, `expires_at`,
     `consecutive_failures`), and the usage windows of the limit book;
   - preference tiers rank first: the policy's `preferred-accounts`, then the
     proxy host's `[credentials] default-accounts` entry for the agent (a
     preference, never a pin), then the rest;
   - the reason is `only_account` when one candidate is left, else `policy`.
   - 🚧 Proposed: the proxy host also applies the model-access map and reserve plan of
     [Credentials-Management.md § Model Access and Reserve Planning](Credentials-Management.md#model-access-and-reserve-planning)
     (`MAS-REQ1`) here, through the same planner library; it changes new bindings only, and the
     opening request may carry a `model` hint for it. Step 5 ignores holds.
   - 🚧 Proposed: before every stage below, an entitlement gate (`MAS-REQ6`) removes the candidates whose
     current plan does not grant the agent or the requested `model`, or whose entitlement is unknown
     for a need that requires a known one, reading the proxy host's own custody store and limit book
     (never a device's claim). A named binding (step 1) is explained, not gated. An affinity or
     hint (steps 2 and 3) whose account the gate removes is not honored as a preference: a hint
     that starts a new session leaves the opening to the next step, and the opening's answer lists
     that account in `selection_excluded` with its reason; the continuing affinity of a live
     session is re-bound with reason `entitlement_lost` by the runtime-switch path (`OD-21`;
     interactive: with confirmation). An interactive opening is never stranded: the device runs
     the confirm-or-name escalation of
     [Credentials-Management.md § Entitlement gating](Credentials-Management.md#mas-entitlement),
     and a named account then binds at step 1 with a `selection_warning`.
   - ✓ Implemented (`ah_credentials::admission` and `ah_credentials::selection_admission`, applied at
     the proxy host by `candidate_order_admitted`; the deferral is `remote_proxy_admission_deferred`):
     before the score, a 5-hour admission stage keeps the candidates that fit their
     account's remaining 5-hour capacity (`MAS-REQ2`,
     [Credentials-Management.md § Five-hour admission](Credentials-Management.md#mas-admission)).
     The opening request may also carry `launch_class`, `deferral_age_ms` and `burn_hint`; an
     interactive opening is never refused (an override carries a `selection_warning`), and an
     opening of another class that nothing admits is answered `409 remote_proxy_admission_deferred`
     with `retry_after_ms`. The request type rejects unknown fields today, so a device sends the
     added fields (`model`, `launch_class`, `deferral_age_ms`, `burn_hint`) only to a proxy host
     that advertises them, and only a device that sends a non-interactive `launch_class` can
     receive the `409`; a repeated opening of one AH session id is answered by step 2 and is not
     refused for load (step 3 says how it counts). A named binding (step 1) and the continuing
     affinity of step 2 skip admission and the concurrency bound but count as load; the other
     hints of steps 2 and 3 skip the ranking but are honoured only below their account's bound
     and when admission did not refuse it, and step 5 binds only below the bound and keeps its
     reason.
   - ✓ Implemented, inactive until a claim owner is configured (VAR-REQ3, decisions Q120 and Q121
     of [Vault-Account-Credentials.md](Vault-Account-Credentials.md#pooled-credentials-admission-and-central-assignment-var-req3)):
     the pool's admission hook (`ah_credentials::pool_admission`, `held_after_pool`) acts on the
     accounts held back as limited, before this stage. An account held only for its tried
     credential's own fault (account health, Q95) stays a candidate while its pool has an unused,
     usable member; an account held for its usage limit stays held, since every member shares it
     (Q86). It changes nothing else: no step is added and the order is unchanged.
5. **Load fallback.** When no permitted candidate passed step 4 because each
   is at its concurrency bound, backed off or limited, the least-loaded
   permitted active account **below its concurrency bound** that the
   admission stage did not refuse is bound (limited accounts last, and only
   while no account that is not limited is merely at its bound: an account
   that cannot serve the session is no way around the cap; ties:
   preference tier, then earliest weekly reset, then name; the decision reason
   says when the reset decided, not on the wire), reason `load_fallback`.
   Among limited accounts the one whose limit lifts first comes first;
   load, then preference tier, then earliest weekly reset, then name break
   its ties (🚧 proposed,
   [issue](../issues/2026-12-25-with-every-account-limited-the-remote-load-fallback-binds-the-least-loaded-account-not-the-one-whose-limit-lifts-first.org);
   decision Q98,
   [Credentials-Management.md § Accounts known to be at a limit](Credentials-Management.md#accounts-known-to-be-at-a-limit)
   rule 1). The
   fallback never binds an account at its bound or one the gate refused (the
   manager's direction of 2026-11-17: the fail-safe cap holds at every binding
   path). When every remaining account is at its bound, the opening takes the
   outcome of `OD-25`
   ([Credentials-Management.md § Five-hour admission](Credentials-Management.md#mas-admission),
   "When no account passes"): an interactive opening is bound above the bound
   of the account this step's order puts first, reason `cap_override`, with
   the warning logged at WARN; any other opening is answered `409
remote_proxy_admission_deferred` with cause `concurrency_cap` and
   `retry_after_ms` of one minute. The fallbacks of the local launcher's scored
   strategy (`PolicyFallbackMostRecentlyUsed`, the every-account-at-its-limit
   choice and its single-account shortcut) keep the same bound and end in the
   same outcome, through the same library (`ah_credentials::new_binding_bound`,
   `ah_credentials::bound_exhausted_outcome`); the launcher's other
   strategies and its account resolution do not apply the bound yet
   ([Credentials-Management.md § Five-hour admission](Credentials-Management.md#mas-admission),
   "Every binding path", _Status_). A runtime switch
   (`alternates_only`) moves a live session and is not a new binding: it may
   still move to an alternate at its bound, and never fails for load.

🚧 Proposed, pending operator: banked reset credits (Codex) add no step to this order. A reset-backed
depleted account is supply for the planner and a candidate only after a claim completed
([Credentials-Management.md § Banked reset credits](Credentials-Management.md#mas-reset-credits)). A claim
is never traffic of a capture session (the capture allow-list refuses the reset-credit endpoints,
[LLM-Request-Capture.md](LLM-Request-Capture.md)); it is a call of the account's **claim owner** (the
planner owner), so a proxy host that holds the credential of an account whose claim owner is elsewhere
only proposes a claim and never calls the consume endpoint (`MAS-INV24`, gap G1 double-claim race). The
host's usage reads are passive: they never send the reserve header (`MAS-INV22`).

An account chosen by steps 2-5 whose credential cannot be presented
(a rotating login this host does not hold, an unsupported payload) is set
aside and the choice repeats; when none can be, the last refusal is
answered. An agent with no active account at all is `remote_proxy_no_account`
(the only code `llm-proxy.unserved-agents = "direct"` falls back on, Q31).

<a id="a-session-whose-account-leaves-the-pool"></a>

**A session whose account leaves the pool (decision Q118).** The proxy
resolves a session's bound account again for every `CONNECT`, every
request on a connection whose session another connection switched, and
every answer of an auth host. When the account is then gone from the proxy
host's registry (`remote_proxy_account_not_found`, an operator's
`ah credentials remove`) or not active (`remote_proxy_account_inactive`: a
status other than active, a credential another device now holds, an
interrupted handover), the proxy does not refuse a session that did not name
it. It moves the session before it answers:

- the account is chosen as for a new unnamed session of the same agent
  under the session's policy (steps 4 and 5), without the lost account and
  without the affinity record and hint, which named it. Unlike a runtime
  switch's alternate, a limited account may be chosen: the session has no
  account to stay on, and a limited one serves it after its reset. The
  normal limit handling then applies to it as to any bound account
  ([§ Runtime switching](#runtime-switching-and-wait-out)): a request on it
  while it is known limited is switched before sending to a permitted
  alternate that is not limited (`known_limited`) when the wait-out rules
  call for a switch and one exists, and a limit it meets is held, switched or answered `429` as for any
  other account;
- the session, its affinity record and its `session.json` are re-bound to
  it, and the move is the event `account_switched` with `from_account` the
  lost account and reason `account_removed` or `account_inactive`, logged
  and counted like every switch;
- connections of one session that meet the loss together move it once, and
  a move counts in the live load of the next selection;
- with no account left (none permitted, or none that can be presented
  now), the request is refused `403` `remote_proxy_no_account`, with a
  message that names the lost account and what happened to it; a policy
  that admits no account names its own cause
  (`disjoint-repository-llm-policy`). The binding is kept, so the session
  moves once an account is added back.

A named session (step 1) is never moved: its refusal stays
`remote_proxy_account_not_found` or `remote_proxy_account_inactive`. Nor is
a session over any other refusal of its account (locked, unsupported, a
held login's own failure): those keep their codes. A tunnel already open
keeps the credential it was opened with until it closes; the next `CONNECT`
moves the session. ☐ Planned instead: the proxy closes such a tunnel, an open
WebSocket included, as soon as it learns that the account was removed or handed over. A turn
that is running on it is cut once. The agent reconnects, and that `CONNECT`
moves an unnamed session or refuses a named one, as above. _Design choice, 2026-12-27._ The device's relay needs no new session for any of
this, so relays built before Q118 recover as soon as the proxy runs it.

## Selection strategies

Serves: SVSB-REQ7, ACCP-REQ1.

<a id="astr-req1"></a>

### ASTR-REQ1: An automatic choice names its strategy, and `balanced` is the default

Approved by the operator on 2026-11-12.

A **strategy** is the name of the rule that orders the candidates when an
account is chosen without being named: at a launch that picks **Auto** in the
[account picker](Credentials-Management.md#account-picker), and at an
operator-initiated switch to **Auto**
([§ Operator-initiated switch](#operator-initiated-switch)). The pickers list
the strategies by name, the requests below carry one by name, and the proxy
host advertises the names it serves.

- **`balanced` is the default** (title "Balanced (default)"), and is what every
  unnamed choice uses: the scored selection of
  [§ Which account a session gets](#which-account-a-session-gets) step 4, with
  step 5's load fallback. It has no definition other than that step; this
  section restates none of it. A request that names no strategy uses
  `balanced`. **`auto` is accepted wherever a strategy name is, as an alias
  meaning the default strategy**: a request that carries `auto` is handled as
  one that names `balanced`, and the response and the pickers name `balanced`.
- **A strategy replaces only the ordering of step 4.** The candidates (active,
  unencrypted, permitted by the policy, not limited), the exclusion of the
  current account on a switch, the per-account cap and step 5 are the same for
  every strategy, and steps 1 to 3 (a named account, the affinity record, the
  device's hint) come before any strategy and are not affected by it.
- **The set is open.** A strategy is a lowercase kebab-case name; the table
  below gives each one's ordering.
  A name the proxy host does not serve is refused (`400`
  `remote_proxy_unknown_strategy`, which lists the names it serves).

Each strategy below is approved by the operator on 2026-11-12.

| Strategy        | Ordering of step 4                                                                                                                                                                                                                                                        |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `balanced`      | the default: the scored selection of step 4, which weighs the preference tiers (the policy's `preferred-accounts`, then the host's `default-accounts`), each account's live load against the per-account cap, its health back-off and the usage windows of the limit book |
| `highest-limit` | the account with the most headroom in its binding window first (ties as `balanced`); the proxy host's counterpart of the local `--accounts-strategy highest-limit`                                                                                                        |
| `round-robin`   | the account used least recently by this proxy host's sessions first, so consecutive unnamed choices cycle (the counterpart of the local `round-robin`)                                                                                                                    |

**Headroom and recency `[status:proposed]`.** A strategy reorders only the accounts the scored selection ranked: the
accounts a hint named come first as before, the accounts the load fallback
adds follow, and an account the cap, the limit book or the five-hour
admission excluded stays excluded. For `highest-limit` the binding window of
an account is the account-wide window (5-hour, weekly) with the smaller share
still unspent, and an account with no reading ranks after every account with
one. For `round-robin` the use of an account is the latest request of an
open capture session of this host bound to it, and an account no open session
of the host is bound to comes before every account that has one. Ties keep
the scored order.

The local `--accounts-strategy` values `default`, `round-robin`, `highest-limit`
and `auto` are shipped for launches that select on the device
([Credentials-Management.md § Known Gaps](Credentials-Management.md#known-gaps-work-in-progress)).
`auto` is the alias of the default strategy `balanced`. `default` prompts or
follows the most recently used account, so it is not a picker entry. The
pickers list `balanced`, `highest-limit` and `round-robin`, in that order, as
the Auto entries.

How a strategy name travels:

- **Operator-initiated switch:** the optional `strategy` field of
  `POST /api/v1/sessions/{id}/account-switch`
  ([REST API § Switch Session Account](REST-Service/API.md#switch-session-account)).
- **Launch on the proxy host:** the capture-session request carries the
  optional `selection_strategy` (a name; absent or `auto` means `balanced`), and a host that serves strategies advertises
  the capability `selection_strategies` with the names, in the `capabilities`
  of its public `GET /.well-known/agent-harbor/health`. As for the other added
  fields ([§ The capture-session request](#the-capture-session-request)), a
  device sends it `[status:proposed]` only when the launch chose `highest-limit` or `round-robin`
  (a launch of `balanced`, `auto`, a named account or no strategy sends
  none), so such a launch is the request a host that predates strategies
  accepts; that host refuses the field as an unknown one (`400`
  `remote_proxy_invalid_capture_session_request`), and the device then
  refuses the launch with `remote_proxy_unknown_strategy`, naming the strategy
  and `balanced` as the only one served, instead of running on another
  strategy.
- **Launch on the device:** `--accounts-strategy NAME`, as shipped.

## Affinity

Serves: RAR-REQ6.

A capture session is bound to one account for its lifetime; a runtime switch
re-binds it. The binding is durable on the proxy host:

- `capture-sessions/<id>/session.json` records the bound `account`, its
  `account_source` and the session's `llm_policy`, rewritten atomically on a
  switch, so a restarted proxy reloads the session on the same account under
  the same policy. The AH-session affinity record below is the binding's
  authority and `session.json` follows it: a switch writes the affinity
  record first and `session.json` after, and a capture session reloaded
  with a `session.json` account that differs from its affinity record's is
  bound to the affinity record's account.
- `session-affinity/<sha256("<agent>:<ah_session_id>")>.json` (`0600`)
  records the session's current account per AH session id, across capture
  sessions and devices. A relay that opens a new capture session after its
  old one expired, a crash-restored session and a `switch-os` continuation
  carry the same AH session id, so they land on the same account (step 2).
- `native-session-affinity/<sha256("<agent>:<conversation id>")>.json`
  (`0600`) records, per agent conversation, the account the capture session
  was bound to when it last received a request naming the conversation
  (decision Q119). The proxy reads the id from the request's own
  conversation header: Claude Code's `X-Claude-Code-Session-Id`, Codex's
  `thread-id` (its `session-id` when it sends no `thread-id`), on HTTP/1.1,
  HTTP/2 and the Responses WebSocket handshake alike, as a canonical
  lowercase UUID; a request that names none, or names something else,
  records nothing. It is written when a capture session first receives the
  conversation and again on its next request after the session's account
  changed, so it follows runtime switches (a request detoured or replayed on
  another account moves it only with the binding), and rewritten on a
  request more than an hour after its last write, so a conversation in use
  keeps its record. The header is the agent's, so the record is bounded: a
  capture session records at most 64 conversations, and a record not
  written for 24 hours (longer than any provider prompt cache lives) is
  removed when the proxy opens its state and at most hourly when a new
  record is written. Two live capture sessions
  of one conversation on different accounts leave the record on whichever
  wrote last. A launch whose passthrough arguments continue a
  conversation (`--resume U`, `--resume U --fork-session`, `codex exec resume
U`, `codex exec fork U`) is a new AH session that no AH-session record or
  device hint names; it sends `continues_native_session: U` and lands on the
  account that served `U` (step 2). A fork's requests name its own new
  conversation id, so a fork of the fork follows the same account. This is
  how a Manager host keeps a baseline and every fork of it on one account
  without naming it: the forks follow whatever account the baseline got; a
  launch that must use one account regardless names it with `--account`.
- A fork child has a new session id. Its opening names the parent's AH
  session id as `forked_from`, so it lands on the account the parent's
  affinity record holds now, after any runtime switch (step 2). Its device
  row inherits the parent's `associated_account` (RAR4), which the device
  sends as the hint (step 3) for a parent the proxy has no record of.
- `capture-sessions/<id>/events.jsonl` (`0600`) logs `account_selected`,
  `account_switched`, `waiting_for_limit_reset` and `limit_wait_completed`
  with the accounts, the reason and the reset time: switches are reported
  against the capture session id.
- **The operator's log.** An operator must be able to tell from the logs
  alone which account a device's launch got, without the session files.
  The proxy logs, at `info`, one `issued capture session` line per capture
  session, with the `device_id`, the `ah_session_id`, the
  `capture_session_id`, the `agent`, the `account` label and the
  `selection_reason`. Every account event above is logged as it is written
  (`capture session account event`), with the same three ids and its
  `account`, `from_account` and `reason`. A capture session the proxy
  refuses is logged with the device id and the refusal code, and with the
  AH session id once the request was read; so are a request refused for
  want of a credential and the `no permitted alternate account` line that
  says why a fault reached the agent. On the device, the launch logs one
  line when its capture session is opened:
  `the remote LLM proxy bound the launch to an account`. It names the
  `ah_session_id`, the `capture_session_id`, the `agent`, the `account`
  label, the `selection_reason` and the proxy. It goes to the launching
  `ah` process's log (`agent-harbor.log`); the resident daemon's
  `daemon.log` does not see launches. A capture session the relay reopens
  mid-launch (its old one expired or was evicted) is recorded in the
  relay's tunnel log and, as an `issued capture session` line under the
  same AH session id, in the proxy's log. None of these lines carries a
  credential, a placeholder's value or a token.

The device records the answered account as the session row's
`associated_account` when the row has none (lineage reason `initial`). The
row does not follow later proxy-side switches; the proxy's affinity record
does, and outranks the hint for the same session id.

The account's prompt-cache boundary (RAR1) is the account itself: the proxy
never presents two accounts within one request, and a switch happens only on
the conditions below.

## The portable policy

Serves: RAR-REQ1, RAR-REQ2, RAR-REQ3, RLP-REQ6.

The device's effective policy is evaluated against its own accounts
(`EffectiveRepoLlmPolicy`), which may not exist in remote mode. The capture
session therefore carries the policy **before** that evaluation
(`ah_credentials::remote_policy::PortableRepoLlmPolicy`):

```json
{
  "repositories": [
    {
      "id": "<governed repository id>",
      "allowed_providers": ["anthropic", "openai"],
      "account_sets": [["company-a-work", "company-a-backup"]]
    }
  ],
  "preferred_accounts": ["company-a-work"]
}
```

- One entry per governed repository, $\text{GovernedRepos}(S)$ (remaining
  plus history-exposed, RAR-REQ3), with its intersected
  `allowed-providers` (absent: unrestricted) and one account-token set per
  constraint that applies to it (its intersected `[repo.llm-policy]
allowed-accounts`, each matched trusted routing rule's
  `allowed-accounts`). An account is permitted by the repository when its
  provider is allowed and it matches a token of every set, exactly as the
  local resolver decides (`resolve_effective_repo_llm_policy`).
- The session's persisted allow-lists (RAR4) are one more entry,
  `"persisted-session-policy"`, so a continuation never widens.
- `preferred_accounts` are the matched rules' `preferred-accounts` tokens.
- The device fails as before on what does not depend on accounts: an empty
  provider intersection, `default-unmatched-policy = "deny"` with an
  unmatched repository, an invalid routing rule. "No configured account is
  permitted" is the proxy host's to decide.

The proxy evaluates it against its own registry
(`PortableRepoLlmPolicy::evaluate`, the local resolver's final phase) and
gets an `EffectiveRepoLlmPolicy` over its own accounts, which every step
above uses. Tokens are the user's own labels from trusted configuration
(user, workspace, organisation routing rules), resolved on the device: a
repository still never carries a personal account label (RAR-REQ2), and
labels match within the proxy host's registry, which is the same user's
(or team's) credential namespace.

**Refusal.** When no account of the proxy host for the agent satisfies the
policy, the capture session is refused `403` with
`disjoint-repository-llm-policy` (the code of a local launch's
`DisjointRepositoryLlmPolicy`), naming the governed repositories and the
candidate accounts. It is not `remote_proxy_no_account`, so
`unserved-agents = "direct"` never turns it into a direct launch.

**Trust.** The proxy honours the device's policy as a narrowing only. The
device is authenticated by its device token, and that token already lets it
name any proxy-host account with `account`; a missing, stale or tampered
policy can therefore only fail to narrow, never widen what the token
permits. The proxy never adds accounts to a policy, and the policy is
re-evaluated against the registry on every selection, so an account added
later is admitted only if the policy's tokens name it.

## Runtime switching and wait-out

Serves: RLP-REQ1, RAR-REQ4, RAR-REQ8.

On an upstream `429`, `401` or `403` to a request the proxy forwarded, before
anything is passed to the agent, the proxy reads the answer's body (at most
64 KiB; a larger one is passed on untouched) and classifies the fault on the
body's decoded content
([§ Fault bodies are read decoded](#fault-bodies-are-read-decoded))
(`classify_upstream_fault`, with the limit book's held window as the cached
reset). It then decides with `decide_rate_limit_action`:

- the threshold $N$ is the proxy host's
  `[credentials.switching] wait-out-session-limit-up-to` (default 15m);
  the hold limit is `client_hold_limit(agent)`;
- a permitted alternate is the scored selection of
  [§ Which account a session gets](#which-account-a-session-gets) step 4,
  under the session's policy, without the accounts this request was already
  sent on and without the limited ones; a named session has none;
- **wait out, hold:** the request is held for $\Delta t$ and replayed on the
  same account (`waiting_for_limit_reset`, then `limit_wait_completed`);
  at most the hold limit in total per request;
- **wait out, park:** a wait-out the hold cannot serve (the request's holds
  so far plus $\Delta t$ exceed the hold limit), with no permitted alternate
  (a named session has none), is answered with `waiting_for_limit_reset`
  carrying a `park` intent (`reset_at_ms`, the binding generation); the
  device's daemon parks the session `Dormant` and resumes it at the reset on
  the same account through the `Dormant` delivery path, and a repeated intent
  for the same generation changes nothing. With a permitted alternate the
  session switches, as a far reset does (`account_switched`, reason
  `rate_limit`; decision Q114), whatever $\Delta t$ is against $N$. A near
  reset is thus kept on the account only while the agent's hold can absorb
  it: for Claude Code, whose hold limit is 328 s, a reset between 328 s and
  $N$ away switches when an alternate is permitted, and parks the session
  otherwise;
- **switch:** the capture session and its affinity record are re-bound to
  the alternate (`account_switched`), and the request is replayed at once
  with the alternate's credential; every connection of the session uses it
  from its next request;
- **a `401`** is decided by account health ([§ Account health](#account-health),
  decision Q95), not by the rule above: to an account that is not
  unhealthy, the request alone is **detoured** once to a permitted alternate
  (`request_detoured`) and the session stays where it is; to an unhealthy
  one, the session is switched as above (`account_switched`, reason
  `account_unhealthy`);
- an account removed from the pool or made inactive moves an unnamed session
  as [§ A session whose account leaves the pool](#a-session-whose-account-leaves-the-pool)
  says (`account_switched`, reason `account_removed` or `account_inactive`,
  decision Q118), when the proxy next needs the account's credential, with
  no fault from the provider;
- a fault to a request sent on the account the session has since left (another
  connection switched it) is replayed at once on the session's current
  account, when that one is not limited and this request has not been sent
  on it, instead of switching again;
- anything else (`FailClosed`, an overload, a request error) is passed on.

**Roll-over bound (decision Q94).** The roll-over continues while an account
the session may use (its policy, the affinity rules, and for a named session
only the named account) is neither limited nor already tried by this
request; it is not cut off at a fixed count. The rules, for every agent and
provider that goes through the replay:

- **Known-limited accounts cost nothing.** An account the limit book holds as
  limited is never an alternate, so no upstream request is sent on it. When
  the session's own account is held as limited and the decision rule would
  switch away from it (its reset is beyond the wait-out threshold), the
  session is switched to a permitted alternate _before_ the request is sent
  (`account_switched` with reason `known_limited`). So is a reset within
  the threshold that the agent's hold limit cannot wait for (decision Q114).
  A reset the hold can wait for is still waited out on it, and with no
  alternate the account's own answer decides.
- **One attempt per account per request.** Each account a fault came from is
  noted in the request's replay history and excluded from its alternates; the
  one replay on the same account is a wait-out hold, after its reset.
- **Safety bound.** The upstream attempts of one request are at most one per
  account it tried plus four holds (`replay_bound`, `MAX_HOLDS_PER_REQUEST`);
  a request on one account is held at most four times, as before Q94. The
  accounts tried never exceed those the session may use, so the bound grows
  with them.
- **Marks are shared.** An account is marked limited at its fault, before the
  decision, so every concurrent request of every session skips it from then
  on, however this request ends.
- **The last `429`.** A `429` reaches the agent only when no permitted account
  is left untried and unlimited (a wait-out that cannot hold switches while
  one is, decision Q114). When
  every account the session may use is limited, it names the earliest reset
  among them — the soonest the agent's retry can be served — not the reset
  of the account that answered last, everywhere the agent reads a reset:
  - `Retry-After`, always: the delay rounded up to whole seconds, at least
    one; `retry-after-ms` too when the answer carries it (the SDKs read it
    first);
  - `anthropic-ratelimit-unified-reset` (Unix seconds), when present: the
    reset Claude Code shows on a usage limit (it reads that header with
    `-representative-claim`; Claude Code 2.1.300);
  - in OpenAI's `usage_limit_reached` error body, `resets_at` (Unix seconds,
    what Codex shows) and `resets_in_seconds`, each when present.

  Apart from `Retry-After`, nothing the provider did not send is added. The
  per-window headers (`anthropic-ratelimit-unified-<window>-*`, `x-codex-*`)
  still describe the windows of the account that answered last. A named
  session's `429` is the provider's own, unchanged.

A `401` to a login the proxy refreshes, other than the organization refusal
(§ The organization refusal), is not a switch: the login is refreshed, and a
held login's `401` is passed on (Q21) while a Google login's request is
replayed once with the new token
([Remote-LLM-Proxy-Google-Logins.md § Serving without custody](Remote-LLM-Proxy-Google-Logins.md#serving-without-custody)).
Only the account-bound headers change on a replay; the body is the one the
agent sent. Only a `401`, `403` or `429` is
replayed, and only after its whole body (at most 64 KiB) has been read and
before any byte of it is passed on; a response already streaming to the agent
is never replayed.

### Fault bodies are read decoded

Serves: RLP-REQ1. Decision Q116.

The proxy forwards the agent's `Accept-Encoding` upstream unchanged, so the
provider may compress a fault answer, and Anthropic does: a request offering
`gzip, deflate, br, zstd` (Claude Code's) gets even a small `401` or `403`
with `content-encoding: br`. Every decision read from a fault body (the
organization refusal, the account-level `403` markers, the `401` class
recorded as health evidence, the limit and usage-limit bodies of
`classify_upstream_fault`, OpenAI's overload `503`, the `usage_limit_reached`
reset rewrite) reads its **decoded content**:

- the body is decoded once, when it is buffered (`buffer_fault_body`), from
  every coding its `Content-Encoding` names: identity, `gzip`/`x-gzip`,
  `deflate` (zlib-wrapped or raw), `br` and `zstd`, and a list of them
  (several codings, or several header lines) undone last to first
  ([RFC 9110 § 8.4](https://www.rfc-editor.org/rfc/rfc9110#section-8.4));
- the decoded content is bounded by the same 64 KiB as the encoded body,
  enforced while decoding, so a compressed body that expands past it is
  never decoded to its end;
- a body that does not decode (an unknown coding, a corrupt stream) or
  whose content passes the bound is classified as **matching no rule**:
  the decision sees an empty body, so only the status and headers inform
  it (a `429`'s reset headers still do); passing the answer on is never
  blocked by a body the proxy cannot read;
- what is passed on to the agent is **unchanged**: the provider's encoded
  bytes and its headers, `content-encoding` included. A `gzip` body is the
  HTTP client's own exception, not this rule's: `reqwest` 0.12 is built
  with its `gzip` decompression only, and decodes a response whose
  `content-encoding` is exactly `gzip` whoever set `Accept-Encoding`,
  dropping that header and `content-length`, so a `gzip` fault was already
  classified decoded and reaches the agent decoded (as before this rule).
  The one exception the proxy makes is
  a body the proxy itself rewrites (the earliest-reset `usage_limit_reached`
  body, Q94; the overload hand-off of
  [Halt-Discovery.md § Provider overload absorption](Halt-Discovery.md#provider-overload-absorption)):
  it is written from the decoded content and sent without
  `content-encoding`.

Before this rule the body was classified as the raw bytes the provider sent,
so a brotli-compressed organization refusal was not recognised and three
accounts stayed healthy and selected while refusing every request
(2026-11-07,
[issue](../issues/2026-11-07-an-organization-that-disabled-claude-code-subscription-access-strands-sessions-on-its-accounts.org)).

### Model groups

Serves: RLP-REQ1, RAR-REQ8. Decision Q128.
☐ [ABG-M2](../milestones/2026-11-30-Account-Binding-and-Selection-Gaps.milestones.org)

Google meters an agy plan in two **model groups**, each with its own 5-hour
and weekly limit
([AntiGravity-Cloud.md § Limits & Quota Mechanics](3rd-Party-Agents/AntiGravity-Cloud.md#limits--quota-mechanics)).
For an agy account the proxy therefore holds a group, not the account. The
accounts of every other agent have no model groups, and nothing in this
section applies to them.

**Which group a model belongs to.** The group follows from the model id the
request names in its body (`model`), compared without case:

| Model id begins with | Group         |
| -------------------- | ------------- |
| `gemini`             | `gemini`      |
| `claude`, `gpt`      | `third_party` |
| anything else        | none          |

A quota refusal of a request that names no model takes the group of the
`model` in the refusal's `ErrorInfo.metadata`, when there is one.

**The reset a refusal states.** In a `429` to an agy account the proxy reads
Google's error details (`error.details[]`, also when the body is an array
holding one error;
[error_details.proto](https://github.com/googleapis/googleapis/blob/master/google/rpc/error_details.proto)):

- `quotaResetTimeStamp` (RFC 3339) and `quotaResetDelay` (a duration such as
  `539.477544ms` or `51h12m3.5s`) in the `metadata` of a
  `google.rpc.ErrorInfo`;
- `retryDelay` (`51820.638s`) of a `google.rpc.RetryInfo`, only beside an
  `ErrorInfo` whose `domain` is `cloudcode-pa.googleapis.com` or a host name
  ending in `-cloudcode-pa.googleapis.com`.

The reset is the latest of those that lie ahead. A refusal whose `reason` is
`MODEL_CAPACITY_EXHAUSTED` or `MODEL_CAPACITY_EXCEEDED` states no quota reset.
A reset stated here takes precedence over `Retry-After`; without one, a
`Retry-After` the refusal carries is its stated reset, and the refusal logs
no warning.

This format is known from Google's published types and the open-source Gemini
CLI, not from a refusal captured in production. When a `429` classified as a
limit states no reset the proxy recognises, the proxy logs one warning that
names the body's fields (their paths, and which known `google.rpc` detail
types are present) and never a value.

**What a hold means.**

- A refusal holds its group on that account until the stated reset, or for
  five minutes when it states none. The other group stays usable.
- A stated reset holds the group for at most 8 days from the refusal: the
  longest window, the weekly one, plus a day. A later reset (a misread unit,
  a year 9999) is clamped to that, and the proxy logs one warning that says so
  and names no value from the body. Without the bound, one odd value would
  withhold the group for ever, since a held group gets no request that could
  clear the hold.
- A refusal of a request with no group holds the whole account for five
  minutes at most, whatever reset it states: the proxy cannot tell what the
  reset covers. The clamp warning is logged only when the 8-day bound
  shortened a hold, never for this five-minute cap.
- A request is held back when its account is held as a whole, or its group
  is. A request with no group (`loadCodeAssist`, a quota lookup) is held back
  only by a hold on the whole account.
- A `2xx` inference answer clears the hold of its own group, under the
  ordering rules of [§ Telemetry and health](#telemetry-and-health). It never
  clears the other group's hold.
- A choice made before any model is known (a new session, an operator's
  switch) treats an account as limited when it is held as a whole or both its
  groups are held, until the first of them is released.

**Restart.** Holds do not survive a restart of the proxy: the limit book is
in memory ([§ Telemetry and health](#telemetry-and-health)). After one, the
first request of each group on each account that is still used up is refused
once and sets the hold again
([issue](../issues/2026-12-01-the-limit-book-lives-in-the-proxys-memory-so-a-second-proxy-or-a-restart-loses-it.org)).

**Switching.** The rules of § Runtime switching and wait-out apply per group:
the known-limited check, the alternates and the earliest reset all consider
the request's group. In addition:

- **All accounts held.** With no alternate for the group, the session stays
  where it is, and no request moves it until an account's group is released.
- **An alternate held for nothing is preferred.** Among the alternates for
  the request's group, an account held for no group and not as a whole is
  chosen before one held for the other group, whatever their scores. The
  session re-binds to it once, as § Runtime switching and wait-out says, and
  stays there until it meets a limit of its own there.
- **Accounts held for different groups.** Only when every alternate is held
  for the other group is the request alone sent on one of them
  (`request_detoured`, reason `model_group_limited`) while the session keeps
  its account. Re-binding would move a session that uses both groups back and
  forth. Such a detour is no last attempt: its answer is handled as any
  answer of the account it was sent on, within the roll-over bound. A `429`
  rolls over to the next alternate by these rules, a suspect `401` is
  detoured once, and an organization refusal makes the detour's account
  unhealthy, not the session's own: the request rolls over and the session
  keeps its account. A further detour among accounts held for the other group
  is reason `model_group_limited` too. The roll-over of a suspect `401`'s
  detour that meets a `429`
  ([§ What each state does](#what-each-state-does)) follows these rules as
  well: when the account that serves the request is held for another group
  than the request's (for a request with no group, for any group), the
  request is detoured there and the session is not switched.
- **A request with no group.** The same preference applies: an alternate
  held for nothing is chosen first and the session re-binds to it. When every
  alternate is held for some group, the request is detoured, not re-bound.

**What the session is told.** When every account the session may use is held
for the request's group, the `429` names the earliest of those groups'
resets: in `Retry-After` as for every agent, and in `quotaResetTimeStamp`,
`quotaResetDelay` and `retryDelay`, each where the answer carries it. Google's
message text is not changed. A passed-on `429` of a request with no group
keeps Google's own reset fields, since the proxy cannot say which group they
describe; its `Retry-After` names the earliest release, as "The last `429`"
in [§ Runtime switching and wait-out](#runtime-switching-and-wait-out) says.

**What the operator sees.** In the status document an agy account lists its
held groups in `limited_groups` (`group`, `until_ms`). `limited_until_ms` and
`account_limited` describe the account as a choice without a model sees it.

## Telemetry and health

Serves: RLP-REQ1.

- The **limit book** (in memory, per proxy process) keeps, per account, the
  latest windows parsed from the limit headers of every non-refused response
  the proxy serves (the AL2 header table, `ah_account_limits::parse_limit_headers`),
  together with per-window timestamped holds (keyed by account-wide plan window
  plus a windowless back-off slot, each carrying its observation time and
  `until_ms`). It is the selection's `LimitSnapshotSource` (`five_hour_risk`,
  `weekly_pressure`, `new_window_bonus`) and the switcher's cached reset.
- An account's active hold (`limited_until`) is the maximum active `until_ms`
  across its hold slots, reconciled as later observations arrive:
  - A time-bounded limit from window headers holds each exhausted account-wide
    plan window (`scope == ""` and `ah_account_limits::is_plan_limit`) in its
    own slot; non-plan (`overage`) and model-scoped windows never hold the
    account. A body-only or `Retry-After`-only limit, a limit without reset,
    and an account-level `403` (the body names a suspension, billing or the
    subscription; five-minute back-off) hold the windowless slot. ☐ An agy
    quota refusal holds the slot of its model group instead
    ([§ Model groups](#model-groups)).
  - On any non-refused response (not `401` or `403`), each account-wide plan
    window reading whose upstream request started strictly after that window
    slot's recorded time clears the slot when `status != limited` (or its reset
    has already passed), or supersedes its `until_ms` when `status == limited`
    with a future reset (shortening or extending the window independently
    without clearing sibling plan windows that remain limited). An out-of-order
    in-flight response whose request started at or before a newer hold was
    recorded neither clears the hold nor overwrites newer window readings.
  - Only a `2xx` answer from a known LLM inference endpoint whose request
    started strictly after a windowless hold was recorded clears that
    windowless slot; `200` answers without limit headers on non-inference
    endpoints (such as `/api/event_logging/v2/batch`, `/api/oauth/profile`, or
    `/v1/models`) clear no hold.
  - In `account_limited_until`, each account-wide plan window compares the
    limit book's hold against the custodian's synced `LimitView` symmetrically
    by observation timestamp (Q86), so a strictly newer `LimitView` reading
    clears or updates a stale local per-window hold just as a strictly newer
    local reading overrides a stale `LimitView` limit.
  - Selection treats both limit holds and back-offs as a hard exclusion
    (step 4). A `401` marks nothing here: it is evidence for account health,
    and only an **unhealthy** account is excluded, until it recovers
    ([§ Account health](#account-health)); account health remains independent
    of quota-limit clearing.
- The registry's health telemetry (`next_verify_after`, `expires_at`,
  `consecutive_failures`) applies through `score_account` unchanged.
- The book is not persisted: a restarted proxy starts empty. Reporting it to
  the server is the remote proxy's ingest, AL17 of
  [Account-Limits-Dashboard.md](Account-Limits-Dashboard.md).

## Account health

Serves: RLP-REQ1, RAR-REQ4. Decision Q95.

The operator's rule (2026-10-27): a `401` from the provider that persists for
a few minutes, or one independently confirmed through a second channel (the
provider's account page, where Credential-Automation can drive it), is a good
reason to mark the account **unhealthy** and switch sessions to another
account. A single transient `401` is not.

### What counts as a `401`

A `401` the provider answered to the credential the proxy presented for the
account, on any host the account serves (an inference call, a usage or
identity lookup), over HTTP or as a refused WebSocket upgrade. It is
recorded under the account's own agent (`<agent>:<name>`, as the limit book
keys it, decision Q39), whichever session met it.

Not counted, because the proxy caused them or the provider did not send them:

- the proxy's own `401`/`407` answers: an unknown or malformed device token
  on `CONNECT` or a base-URL request, a guest relay's key mismatch, a refused
  capture session; these are answered before any upstream request;
- the `401` a switch coordinator sends to an agent (M1′ of
  [Credential-Switching.md](3rd-Party-Agents/Credential-Switching.md),
  approved 2026-10-28): it replaces the provider's answer to the request
  (the limit that switched the session) and is never an upstream status, so
  no health hook sees it (`held_login_remote_launch_e2e`'s M1′ checks find
  no health record and no `account_suspect` after it);
- a `403`: an account-level `403` (suspension, billing) keeps its five-minute
  back-off ([§ Telemetry and health](#telemetry-and-health)), a request-level
  one is passed on. The one exception is the organization refusal, on a
  `403` as on a `401` ([§ The organization refusal](#the-organization-refusal)).

A `401` to a login the proxy refreshes (held, Google, an exchanged Cursor
token) is counted too: the login is refreshed, and the `401` is passed on
(Q21) or, for a Google login, the request replayed once with the new token,
except the organization refusal
([§ The organization refusal](#the-organization-refusal)). A refresh that
works is followed by a success, which ends
the episode; one that does not leaves the `401`s coming.

### States

```text
            401              401s span >= window (>= min count),
healthy ----------> suspect -- or the second channel confirms -----> unhealthy
   ^                 |   |                                              |
   |  success,       |   | no 401 within the window of the last one     |
   +-- verified -----+   +---> lapsed (healthy)                         |
   +------------------- success, verified (re-auth, new login) ---------+
```

- **Suspect**: the first `401` of an episode. The record keeps when it
  began, how many `401`s came, the last one's class (the provider's error
  code: `authentication_error`, `invalid_api_key`, `UNAUTHENTICATED`,
  `invalid_token`; `http_401` when the body names none; never the message)
  and the thresholds in effect. One second-channel check starts
  ([§ The second channel](#the-second-channel)).
- **Unhealthy**: the `401`s **persisted**: at least `auth-failure-min-count`
  of them (default **2**; a smaller value counts as 2), the first and the
  latest at least `auth-failure-persists-for` apart (default **3 minutes**,
  clamped to 30 s - 1 h), with no gap between two of them longer than that
  window and no success in between; or the second channel **confirmed** the
  failure. Both keys are in `[credentials.switching]` of the proxy host's
  configuration file (`serve-remote --credentials-config`,
  [Configuration.md](Configuration.md)).
- **Lapsed**: a suspect episode whose latest `401` is more than the window
  ago without another is over: the account is healthy, and a later `401`
  opens a new episode. One stray `401` followed by silence therefore never
  marks an account, however long the silence. The same holds for an agent
  that is idle between requests for longer than the window: each of its
  `401`s opens a new episode, so persistence alone never marks its account.
  Its requests are still served (each is detoured, below), and another
  session's `401`s, or the second channel, mark the account; a busy agent,
  whose requests are seconds apart, is the one that meets the rule. The gap
  rule is deliberate: `401`s minutes apart with nothing between them are
  not evidence that one fault persisted.
- **Recovery**: a successful answer (status below 400) to the account's
  credential, from any session (a named session keeps using an unhealthy
  account, and its success heals it); or a successful verification the
  registry records after the episode began (`ah credentials verify`, a
  re-authentication or new login that verifies, `HealthTelemetry::record_success`),
  which is also the operator's way to clear a mark once the credential is
  fixed. A second-channel denial is not a recovery. An organization refusal
  recovers by the verification alone, never by a success
  ([§ The organization refusal](#the-organization-refusal)).

### What each state does

- **Suspect** (decision Q95's conservative choice): the account is **not**
  excluded from selection, the session keeps its binding and its affinity
  record, and nothing is switched. The failing request alone is replayed
  once, at once, on a permitted alternate (the switch's alternate rule:
  scored selection under the session's policy, never a limited or unhealthy
  account, not one this request was sent on): a **detour**
  (`request_detoured`, `from_account` the suspect account, reason
  `suspect_401`). A detour's own fault is recorded (its limit marked, its
  `401` counted). A `429` it meets rolls over within this request as any
  `429` does ([§ Runtime switching and wait-out](#runtime-switching-and-wait-out),
  roll-over bound): as on any roll-over, the session is switched to the
  account that serves the request (`account_switched`, reason
  `rate_limit`; on an agy account held for another group than the
  request's, the request is detoured there instead,
  [§ Model groups](#model-groups)), and the request reaches the agent with a `429` only when
  no permitted account is left untried and unlimited. Any other answer of
  the detour goes to the agent: a request is detoured at most once (a
  detour its organization refuses excepted, § The organization refusal).
  With no alternate (a named session, a single permitted account) the
  `401` goes to the agent. A suspect account's first `401` is
  logged as `account_suspect` (reason: the class) on the session that met
  it. The detoured request's line in `requests.jsonl` names the account
  that served it (the alternate), and its limit headers and its success
  are that account's.
- **Unhealthy**: the account is held back like a limited one, with no reset
  to wait for: no new session is bound to it (except by the load fallback,
  never to one its organization refused,
  when every permitted account is held back), it is never an alternate,
  and a session bound to it is switched to a permitted alternate before its
  next request is sent (`account_switched`, reason `account_unhealthy`). The
  request whose `401` met the rule is replayed on the alternate the same
  way. An unhealthy account names no reset in the agent's last `429`
  (Q94): it is left out of the earliest release. A named session is never
  switched.
- **Removed or inactive** (not a health state, decision Q118): an account
  the operator removed from the pool, or that is not active, is given to no
  new `CONNECT`; an unnamed session bound to it is moved when its next
  `CONNECT` resolves it, before anything reaches the provider, and a tunnel
  already open keeps its credential until it closes (☐ planned: the proxy closes it)
  ([§ A session whose account leaves the pool](#a-session-whose-account-leaves-the-pool)).
  An unhealthy account's `CONNECT` is still answered, and its session moves
  at its first request, as above.

### The organization refusal

An account whose organization does not allow its subscription login is
not a transient fault: an organization admin turned off Claude Code's
subscription access, and every request on the account is refused until an
operator acts. Anthropic answers it with a `401` or a `403` whose message is
"OAuth authentication is currently not allowed for this organization";
Claude Code shows a Team or Enterprise login "Your organization has disabled
Claude subscription access for Claude Code" (its `oauth_org_not_allowed`
error) and stops, and nothing it can do gets past it. Before this rule the
`403` form matched none of the account-level markers and was passed on, so
the fleet's sessions on such an account sat at the message, and selection
kept handing the account out (2026-11-07, two accounts, at least four
launches).

The proxy recognises the answer by that phrase (case-insensitive, on a
`401` or a `403`; `ah_credentials::account_health::is_organization_refusal`),
in the body's decoded content whatever coding the provider compressed it
with ([§ Fault bodies are read decoded](#fault-bodies-are-read-decoded),
Q116), and, on its **first** occurrence:

- marks the account **unhealthy at once**, with no persistence window and
  no second-channel check (they could only confirm what the provider
  already said): cause `organization_refused`, class `oauth_org_not_allowed`,
  the count and times kept as for any episode. A suspect account, or one
  unhealthy for another cause, takes the refusal as its cause;
- switches the session to a permitted alternate and replays the request
  there, as for an unhealthy account's `401` (`account_switched`, reason
  `account_unhealthy`); the agent gets the alternate's answer. A login the
  proxy refreshes is refreshed by its `401` as before, but the refusal is
  not passed on for the agent to retry (Q21's exception: no refresh changes
  it). A detour's own refusal (the request was detoured off a suspect
  account onto one its organization refuses) is detoured once more, within
  the replay bound, with reason `organization_refused`; the session stays
  on its own account. With no alternate (a named session, a single
  permitted account) the refusal goes to the agent: a refusal has no reset
  to park the session until (decision Q37), and the mark is what the
  operator acts on. A refusal of a WebSocket upgrade reaches the agent too: an
  upgrade is neither recognised nor replayed. In a session whose credential shim carries the
  switch ([Credential-Switching-Shim.md](3rd-Party-Agents/Credential-Switching-Shim.md)),
  the switch is ordered through the shim and the agent retries on the
  alternate, instead of the proxy replaying the request;
- holds the account back from selection, more firmly than another unhealthy
  account: it is never the load fallback and no affinity or associated-account
  hint binds a session to it, because unlike a limited account it never
  serves again by itself (a named session that names it is still served).

The mark is not cleared by a successful answer to another endpoint,
because the account's other endpoints (its profile, its usage) keep
answering it while inference is refused. It ends with a verification
recorded after it (`ah credentials verify`, a re-authentication or a new
login), or when the proxy's own re-check finds inference served again
([§ Tracking a refusal to its resolution](#tracking-a-refusal-to-its-resolution),
RLP-REQ7); if the refusal recurs the account is marked again at its first
answer. `ah credentials status` shows it as "refused by its organization".
The `403` form adds no five-minute back-off: the mark alone holds the
account back, so its end makes the account selectable at once.

A build from before this rule cannot read a health file holding the
`organization_refused` cause: its `ah credentials status` shows no health
at all, and a proxy downgraded to it starts with no marks. Builds from this
rule on read a cause they do not know as unhealthy for an unknown
cause, and keep the rest of the file.

### Tracking a refusal to its resolution

Serves: [RLP-REQ7](Remote-LLM-Proxy.md#rlp-req7-an-account-its-organization-refuses-is-tracked-until-its-access-returns).

An organization refusal has an outside cause that the proxy cannot see: an
admin turned the access off, or the subscription is paused (on 2026-11-07
one of the two refused accounts had an unpaid invoice; the provider's answer
is the same for both). It ends when someone outside the fleet acts, at a
time nobody tells the proxy. The proxy therefore finds the end itself, and
keeps the episode where the operator can follow it.

**The re-check.** For every account marked with the cause
`organization_refused`, the proxy sends one re-check off the request path:
the first `organization-refusal-recheck-interval` after the mark (key in
`[credentials.switching]`, default **1 hour**, clamped to 10 minutes - 24
hours), then once per interval while the mark stands, and at most one in
flight per account. A re-check is one minimal inference request with the
account's credential, the request shape of the setup-token probe (one
message, at most one output token, the cheapest model the account's
provider serves to it; [Account-Limits-Dashboard.md § Staleness-triggered
refresh and the setup-token probe](Account-Limits-Dashboard.md#staleness-triggered-refresh-and-the-setup-token-probe)).
It is attributed to no capture session and to no device. Its outcome:

- **`refused`**: a `401` or `403` that is the organization refusal
  (`is_organization_refusal`). The mark stays; the record counts the check.
- **`restored`** (🚧 proposed, [issue](../issues/2026-12-25-an-organization-refusal-re-check-ends-the-mark-on-a-redirect-or-after-a-newer-refusal.org)):
  a `2xx` from the Messages API, or a `429` whose headers or body identify
  the account's own usage limit (the provider authenticated the account and
  answered with its limit). The mark ends with the recovery cause `recheck`
  at once: the account is selectable again (a `429` marks it limited as any
  limit does), and the proxy logs `account_recovered` (reason `recheck`)
  with the episode's duration.
- **`inconclusive`**: anything else (a `3xx`, a `429` that names no limit of
  the account, another `401`/`403`, a `5xx`, a timeout, a credential the
  proxy cannot load or refresh). The mark stays; the next check runs at the
  next interval. A check never refreshes the stored login beyond what a
  request on it would.

🚧 Proposed (the same issue): a check whose request started before the
account's latest refusal (`unhealthy_at_ms`) ends nothing, whatever it
answered: the later refusal is the newer evidence.

The proxy looks for checks that fall due every 30 seconds, so a check starts
at most that late; it goes to the host the proxy routes `api.anthropic.com`
to, follows no redirect, and ends as `inconclusive` (`timeout`) after 30
seconds. The refusal is Anthropic's, so the check is its Messages API
request; an account of another provider that carries the mark has no check
and is `inconclusive` (`unsupported_provider`). The interval in effect when a
check is scheduled sets its time: a changed key applies from the next check
on.

Rationale for ending the mark on a re-check: unlike the profile and usage
endpoints, an inference answer is the very thing the refusal withheld, so
it is first-hand evidence that the access is back. The operator decided
this on 2026-11-08, accepting the proposal that a successful probe clears
the mark rather than only flagging it for a manual verification.

Quota: a refused re-check spends none (the provider served nothing). The
one re-check that comes back `restored` spends one request of at most one
output token per episode; this is the second exception to
[AL-REQ11](Account-Limits-Dashboard.md#al-req11-collecting-limits-spends-no-model-quota),
and it applies only to accounts the provider is refusing.

**The record.** The account's `account-health.json` record
([§ Evidence](#evidence-and-ah-credentials-status)) gains `rechecks`
(count), `last_recheck_at_ms`, `last_recheck_outcome` (`refused`,
`restored`, `inconclusive`) and `last_recheck_detail` (the provider's error
code or the HTTP status, or why the proxy could not make the check, such as
`timeout`; never a body); an ended refusal episode gains `recovered.cause`
`recheck` or `verified`. Two more fields keep the schedule apart from the
mark: `refused_since_ms`, when the organization first refused the account in
this episode (the mark's own time, `unhealthy_at_ms`, moves with every later
refusal, because a verification must postdate the latest one), and
`next_recheck_at_ms`, when the next re-check is due. The proxy sets the
second at the mark (one interval later) and after each check (one interval
after it), so the schedule survives a restart and `ah credentials status`
shows it without knowing the proxy's configuration; a record without it is
due one interval after `refused_since_ms`. The record of an ended refusal
episode is kept **30 days** after it ended (other ended episodes: a day; the
retention applies when the proxy starts and whenever it reads the records, so
the status and the metrics never show an expired one), so the operator can
see when and how it was resolved. A build from before these fields cannot
read a file holding a `recovered.cause` `recheck` (its `ah credentials
status` then shows no health at all, as it does for the `organization_refused`
cause above); builds from this one on read a cause or an outcome they do not
know, and keep the fields they do not know (on a record and at the top of the
file) when they rewrite it.

**The operator's note.** `ah credentials note <account> <text>` (on the
proxy host; `--clear` removes it) stores a short free-text note on the
account's registry entry, with its time: the cause the operator learned and
who resolves it ("unpaid invoice; owner pays by Nov 10"). The registry,
not the health file, holds it, so the proxy remains the one writer of
`account-health.json`. `ah credentials status` shows the note under the
health block, `--json` as `note` and `note_at_ms`; it is never exported as a
metric label.

**Where the operator sees it.**

- `ah credentials status`: AVAILABLE reads `refused by its organization
since <time>`; the single-account view adds the re-checks (count, the
  last one's time and outcome, the next one's time) and the note; an
  episode resolved within 30 days keeps its block, which reads `refusal
resolved <time> by <recheck|verification> after <duration>`.
- The proxy's `accounts` status document carries the same fields for each
  account: `health_cause`, `refused_since_ms`, `rechecks`,
  `last_recheck_at_ms`, `last_recheck_outcome`, `last_recheck_detail`,
  `next_recheck_at_ms`, `resolved_at_ms`, `resolved_by` and the per-outcome
  counts of the metric as `recheck_outcomes`; absent while they say nothing.
- Metrics ([Remote-LLM-Proxy.md § Metrics](Remote-LLM-Proxy.md#metrics)):
  `account_health_cause{agent,account,cause}` (1 for the current unhealthy
  cause), `account_refused_since_timestamp_seconds{agent,account}`,
  `account_refusal_last_recheck_timestamp_seconds{agent,account,outcome}`
  (the outcome of the latest re-check, one series per refused account),
  `account_refusal_rechecks_total{agent,account,outcome}` and
  `account_refusal_resolved_timestamp_seconds{agent,account,cause}` (for
  the 30 days the ended record is kept).
- Grafana (infra, `services/monitoring/dashboards/agent-harbor-control-plane.json`):
  the tables "Accounts refused by their organization" (account, since, how
  long, last re-check and its outcome) and "Accounts whose organization
  refusal ended in the last 30 days" (account, resolved at, by what), both
  built from the series above with no account named in the dashboard; and
  the alert `MclAgentHarborLlmProxyAccountOrgRefused`
  (`infra/services/monitoring/rules/mcl-agent-harbor-org-refusal.yml`,
  warning, `for: 5m`), which fires for each account whose
  `account_health_cause{cause="organization_refused"}` is `1` and names
  it, so the operator learns of it without looking, and resolves when the
  mark ends. The table's last re-check time and its outcome come from the
  one series `account_refusal_last_recheck_timestamp_seconds{outcome}`
  (value: when, label: the outcome), restricted to the accounts currently
  refused and reduced to one row per account (the latest re-check).

### Local mode

The device's own LLM API proxy (`proxy.rs`, the automated credential
switcher of `RAR5`, used when no remote proxy serves the session) follows
the same rule with the same state machine
(`ah_credentials::account_health::AccountHealthBook`):

- every provider `401` the switching loop meets is recorded, and every
  success heals, keyed `<provider>:<account>` (the switcher knows an account
  by its provider and name; an account the launcher did not name is known
  per session, so two sessions' unnamed accounts are never pooled);
- a `401` to an account that is not unhealthy moves nothing: after the
  account's own refreshed token was retried (step 1 of the decision rule,
  unchanged), the request alone is sent once more on the best permitted
  alternate (the switcher's own rule, `SameAccount::Exclude`, under the
  session's policy and its data-source governing set; none when that set
  cannot be read), with the session's credential, binding and
  `associated_account` untouched and no `SessionAccountSwitched`. The
  detour's answer goes to the agent and is attributed to the alternate.
  With no alternate, the provider's `401` goes to the agent (not
  `CredentialsExhausted`: no switch was due);
- an unhealthy account's `401` is decided as before: the session is switched
  (`SessionAccountSwitched`, reason `auth_failure`) and the request replayed
  on the alternate. The local switcher does not move a session before it
  sends: the unhealthy account's next `401` moves it, which the agent does
  not see.

Local mode uses the default thresholds (3 minutes, two `401`s), keeps its
records in memory only (no health file; `ah credentials status` shows the
remote proxy host's) and has no second channel. The switcher does not recognise the
organization refusal yet ([§ The organization refusal](#the-organization-refusal)
is the remote proxy's): there its `401` form counts as any `401`, and its
`403` form is passed on to the agent (the local switcher's own error
classification reads it as a request-level `403`). A local launch's capture
proxy does recognise it: it records the refusal on the device, and local
selection then excludes the account
([Credentials-Management.md § Accounts their organization refuses](Credentials-Management.md#accounts-their-organization-refuses)).

### The second channel

When an episode opens, the proxy starts one check of the account through
Credential-Automation, off the request path
(`ah_credentials::account_health::SecondChannelCheck`, installed with
`RemoteProxyServer::set_second_channel_check`). A check:

- drives the provider's account page in a browser session the account
  already has (its synced soft credential,
  [Credential-Automation.md § The Soft and Hard Credential Model](Credential-Automation.md#the-soft-and-hard-credential-model));
  it **never signs in anew** and never enters a factor: a page that asks
  for a sign-in makes the check `unavailable`;
- only reads the page; it never changes a setting or revokes anything;
- answers `confirmed` (the page shows the account suspended or disabled, or
  the credential revoked or no longer listed), `denied` (the account is in
  use and the credential listed) or `unavailable`, with the time, a fixed
  method name (`account_page`) and a short secret-free detail; never page
  content or a secret, in its answer or its logs.

`confirmed` marks a suspect account unhealthy at once (cause
`second_channel_confirmed`). `denied` and `unavailable` are kept as
evidence; the persistence rule still decides. A result that arrives after
the episode ended (or for an older episode) changes nothing.

Where no check exists for the provider, `unavailable` (method `none`,
"no account-page check is available on this proxy host") is recorded when
the episode opens, and the persistence rule alone applies. ☐ No provider's
check is implemented yet: the hook and its test double are; an
implementation over the account-limits browser pages
(`ah_account_limits::browser_pages`, which already tell a signed-out page)
is the intended first one.

### Evidence and `ah credentials status`

The proxy writes its records to `account-health.json` in its credential
store (format `ah-account-health/v1`; one writer, the proxy; mode `0600`,
replaced atomically), and reads it back at start, so a mark survives a
restart. Per account: `state`, `first_failure_at_ms`,
`last_failure_at_ms`, `failures`, `failure_class`, `window_ms`,
`min_failures`, `unhealthy_at_ms` and `cause` (`persisted`,
`second_channel_confirmed`), `second_channel` (`outcome`, `at_ms`,
`method`, `detail`) and `recovered` (`cause` `success` or `verified`,
`at_ms`). It holds no secret and no response body. Records of ended
episodes are dropped a day after their last event; an unhealthy one is
kept until it recovers.

`ah credentials status` on the proxy host reads it
([CLI/credentials.md § ah credentials status](CLI/credentials.md#ah-credentials-status)):
AVAILABLE reads `unhealthy (401)` (or adds `· 401 suspect`), the
single-account view prints a "Health" block (state and since when, why, the
`401`s and the window, the second channel), and `--json` gives each such
account a `health` object (the record, `state` as of now, and `why`).

### Operator-initiated switch

Approved 2026-11-05 (operator); the account picker and the strategy choice
approved by the operator on 2026-11-12. Serves:
[SVSB-REQ7](Session-Viewer-Status-Bar.md#svsb-req7). The operator chooses
the target, or an automatic strategy, in the
[account picker](Credentials-Management.md#account-picker) behind the account
popup's **Switch Account** button, and confirms the cost.

The operator may switch a session's account before any fault, from the session
viewer's account popup (SVSB-REQ7) or the WebUI's, or with
`POST /api/v1/sessions/{id}/account-switch`
([REST API](REST-Service/API.md#switch-session-account)) carrying either a
`target_account` or a `strategy` (never both):

- the device's daemon forwards the request through the hub to the proxy host
  that holds the session's capture session; that proxy performs it;
- without a `target_account`, the account is the one the named strategy
  chooses ([ASTR-REQ1](#astr-req1); `balanced`, the scored selection of
  [§ Which account a session gets](#which-account-a-session-gets) step 4, when
  none or `auto` is named) under the session's policy, excluding the current and the
  limited accounts; a target must be one the policy permits and not limited;
- the capture session and its affinity record are re-bound as for **switch**
  above (`account_switched`, reason `operator`, recorded as the session event
  `SessionAccountSwitched`); a request in flight finishes on the old account
  and every connection uses the new one from its next request;
- a named session (`--account`) refuses with `409` and the reason
  `pinned`; no permitted alternate is `409` with `no_alternate`; a target the
  policy does not permit is `409` with `target_not_permitted`, and so is, as
  `[status:proposed]`, a target that is limited or unhealthy, that the host
  does not hold, or that already is the session's account. A refused switch
  moves nothing.
- the proxy holds no inbound channel from the hub, so the hub queues the
  switch and the proxy polls for it with its service token and answers it
  ([REST API § Switch Session Account](REST-Service/API.md#switch-session-account));
  the hub records `SessionAccountSwitched` once the proxy answers that it moved
  the session.

The first request after the switch reads no cache the old account wrote
([Prompt Caching](3rd-Party-Agents/Prompt-Caching.md)), so it rewrites the
whole prefix. The viewer's confirmation names the target and states that price
before the switch is sent
([SVSB-REQ7](Session-Viewer-Status-Bar.md#svsb-req7)); the proxy performs
the switch whenever the request arrives and does not itself ask for it.

## Auxiliary calls

Serves: RAR-REQ4.

Here "auxiliary LLM call" is the wider term: it also covers reviewers, ask-expert agents, compaction
and title generation, not only the calls that [Auxiliary LLM Calls](Auxiliary-LLM-Calls.md) specifies.

An auxiliary LLM call on repository content (an `ah review` reviewer, an
ask-expert agent) in remote mode runs through `ah agent start`, so it opens
its own capture session with its own portable policy and is held to it by
everything above. Compaction and title generation run inside the agent on
its session's capture session.

## Implementation

- Portable policy and evaluation: [crates/ah-credentials/src/remote_policy.rs](../crates/ah-credentials/src/remote_policy.rs);
  the shared final phase in `ah_credentials::config::effective_policy_from_resolutions`.
- Proxy-side selection, limit book and settings: [crates/llm-api-proxy/src/remote/selection.rs](../crates/llm-api-proxy/src/remote/selection.rs);
  the registry glue in `RegistryCredentialSource::select`
  ([injection.rs](../crates/llm-api-proxy/src/remote/injection.rs)).
- Durable binding, affinity records, live load, events:
  [crates/llm-api-proxy/src/remote/capture.rs](../crates/llm-api-proxy/src/remote/capture.rs).
- Replay on a fault: `UpstreamRequestHooks::replay_decision` in
  [crates/llm-api-proxy/src/mitm.rs](../crates/llm-api-proxy/src/mitm.rs),
  decided by `ConnectionInjection` (injection.rs); a detour is
  `ReplayDecision::Detour`.
- How a switched session's new account reaches its agent (ACS-REQ1): the
  switch coordinator
  ([crates/llm-api-proxy/src/remote/switch_coordinator.rs](../crates/llm-api-proxy/src/remote/switch_coordinator.rs)),
  consulted by `ConnectionInjection` after every fault-path switch; with no
  credential shim attached to the session it substitutes, as above
  ([3rd-Party-Agents/Credential-Switching-Shim.md](3rd-Party-Agents/Credential-Switching-Shim.md)).
- Account health (Q95): the rules, the record, the health file and the
  second-channel trait in
  [crates/ah-credentials/src/account_health.rs](../crates/ah-credentials/src/account_health.rs);
  the proxy's monitor in
  [crates/llm-api-proxy/src/remote/health.rs](../crates/llm-api-proxy/src/remote/health.rs);
  `ah credentials status` in `crates/ah-cli/src/credentials/status.rs`;
  local mode in `LlmApiProxy::send_provider_request_with_credential_switching`
  ([crates/llm-api-proxy/src/proxy.rs](../crates/llm-api-proxy/src/proxy.rs)).
- Device: `agent::repo_llm_policy::resolve_launch_remote_policy` and
  `agent::remote_llm_proxy::open_capture_session` in `ah-cli`.

## Key Integration Tests

[crates/llm-api-proxy/tests/remote_account_selection.rs](../crates/llm-api-proxy/tests/remote_account_selection.rs),
against the real `serve-remote` binary and simulated providers:

- `twelve_sessions_spread_over_three_accounts_within_the_cap`: 12 interactive
  sessions, 3 accounts, cap 4, no 5-hour reading (bound 2): two each by
  `policy`, then two each by `cap_override`; a 13th is still served,
  `cap_override`.
- `concurrent_openings_stay_within_the_cap`: the same 12 sessions opened at
  once still spread four each.
- `a_session_keeps_its_account_across_requests_restart_and_continuations`:
  across requests, a proxy restart, a new capture session of the same AH
  session (crash restore, `switch-os`) and a fork's hint.
- `a_named_account_wins_but_not_outside_the_policy`.
- `a_governed_session_gets_only_permitted_accounts`, with a policy that
  admits some proxy accounts, and the policy error when it admits none.
- `a_limit_is_waited_out_or_switched_inside_the_policy`: a near reset held
  and replayed on the same account, a far reset switched to the permitted
  alternate and never to the forbidden one, and the session's later requests
  and its affinity record on the alternate, and a named session never
  switched.
- `a_session_without_policy_uses_scored_selection`.
- Decision Q114, with a Claude-shaped limit resetting in ten minutes
  (within the 15-minute threshold, beyond Claude Code's 328 s hold) and the
  admin surface read back:
  - `a_near_reset_the_hold_cannot_serve_switches_to_the_permitted_alternate`:
    the request is replayed at once on the second account and served
    (`rate_limit`); another session still bound to the limited account moves
    before sending (`known_limited`) with no attempt on it; `/status` and
    `/metrics` count both switches and no limit passed on, and `/status`
    names the build.
  - `a_limit_without_a_permitted_alternate_is_passed_on_and_counted`: with
    one account the same limit reaches the agent and is counted in
    `switching.passed_on` and `limits_passed_on_total` as
    `no_permitted_alternate`.
- Decision Q94, with Claude-shaped limits (`anthropic-ratelimit-unified-*`
  headers naming a rejected window and its reset) unless noted; the
  simulated provider counts each account's attempts:
  - `a_request_rolls_over_past_more_than_four_limited_accounts`: six limited
    accounts ranked before the free one; the request is served by the free
    one, each account receiving one attempt; the session's next request and a
    new session go straight to it.
  - `known_limited_accounts_are_skipped_and_new_limits_roll_over`: three
    accounts limited by an earlier request get no attempt; five newly limited
    ones get one each; the free one serves.
  - `every_account_limited_passes_one_429_with_the_earliest_reset`: six
    limited accounts, one attempt each, one `429` whose `Retry-After` and
    `anthropic-ratelimit-unified-reset` both name the earliest reset (the
    first account's), not the last account's.
  - `openai_limits_roll_over_the_same_way`: Codex accounts with OpenAI API
    keys and OpenAI's `usage_limit_reached` body roll over five limited
    accounts to the free one; once it is limited too (resetting latest), the
    agent gets one `429` naming the earliest reset (the first account's) in
    its `Retry-After` and its body's `resets_in_seconds`, with no attempt on
    the known-limited accounts.
  - `concurrent_requests_do_not_hammer_limited_accounts`: three sessions'
    requests roll over the same six limited accounts at once, each served by
    the free one with at most one attempt per account per request; afterwards
    their requests, and a session bound to a limited account through its
    hint (switched before sending, `known_limited`), cost the limited
    accounts no attempt.

- Decision Q95, `a_401_moves_sessions_only_when_it_persists`, with the
  binary's health clock moved by the test (a `test-support` build reads
  `AH_ACCOUNT_HEALTH_TEST_CLOCK_OFFSET_FILE`) instead of waiting: one `401`
  detours the request once and moves nothing, and the next success heals
  the account; `401`s at +0, +2m and +3m10s mark it unhealthy, switch the
  session (`account_unhealthy`), cost it no further attempt and keep new
  sessions off it although it is the host's default; the detoured request is
  logged against the account that served it; the health file holds the
  evidence and no key or provider message.

These are the observables FC10's limit-handling verification relies on: with
N accounts of which N−1 are limited, a request reaches the free one whatever
N is; with all N limited, the agent gets one `429` that names the earliest
reset: for Claude Code the `anthropic-ratelimit-unified-reset` it shows (and
the `Retry-After`), for Codex the body's `resets_at`.

End to end, `e2e_remote_proxy_serves_a_governed_session_within_its_policy`
(`crates/ah-cli/tests/remote_llm_proxy_e2e.rs`): `ah agent start` in a
repository whose policy admits only the proxy host's team account is served
by it (not by the host's default), on a device with no permitted account of
its own; a policy admitting none fails the launch with the policy error and
no provider request.

Unit tests: `portable_policy_evaluates_like_the_local_resolver`
(`ah_credentials::config`; the portable form is the same whatever accounts
the device has, and its evaluation equals the local resolver's),
`remote_policy.rs`, `remote/selection.rs` (choice order, tiers, fallback,
limit book, settings, the Q94 replay bound), `remote/injection.rs`
(`the_last_429_names_the_earliest_reset_wherever_the_agent_reads_one`;
`a_wait_out_the_hold_cannot_serve_switches_when_an_alternate_exists`, the
Q114 decision over the real rule and Claude Code's hold limit),
`remote/capture.rs`
(`bindings_are_durable_and_counted_as_live_load`), the state machine in
`ah_credentials::account_health` (a single `401` then success or silence,
persistence past the window, a gap longer than it, second-channel
confirmation and denial, late results, recovery by success and by
verification, the clamped thresholds, failure classes, the file),
`remote/health.rs` (the second channel through a test double, the file
written and restored), local mode's
`test_local_switcher_moves_a_session_only_when_401s_persist` and
`test_local_switcher_passes_a_single_401_on_without_an_alternate` in
`proxy.rs`, `ah-cli`'s
`e2e_credentials_status_shows_account_health_and_its_evidence`, and on the device
`test_remote_launch_policy_is_sent_whatever_accounts_the_device_has` and
`capture_session_requests_carry_the_policy_and_the_affinity_hint`.

## Decisions

The index of every decision is in
[Remote-LLM-Proxy.md § Decisions](Remote-LLM-Proxy.md#decisions).

- **Q33. Proxy-side selection replaces the configured default.** _Resolved
  (2026-10-23):_ an unnamed capture session gets its account from the
  scored selection over the proxy host's accounts with fleet-wide live load
  (every device's sessions), the per-account cap of
  `[credentials.selection]`, the registry's health back-off and the limit
  book; `default-accounts` becomes a preference tier. Load never refuses
  (load fallback). Rationale: one default per agent concentrates every
  device on one account, and no rollover is possible without a choice.
  _Amended by `OD-25` (2026-11-14):_ load never refuses an interactive
  opening; an opening of another class that finds every account at its
  bound is deferred (step 5).
- **Q34. Affinity key and precedence.** _Resolved:_ named account, then the
  proxy's affinity record for `(agent, ah_session_id)`, then the device's
  `associated_account` hint, then selection. Rationale: the AH session id is
  what crash restore and `switch-os` preserve (RAR4), and the proxy's record
  follows its own switches while the device row does not; a fork has a new
  id, which only the hint carries. Amended by Q119: the conversation record
  comes after the AH-session record and before the hint.
- **Q35. The policy travels in portable form.** _Resolved:_ per governed
  repository its providers and account-token sets, plus preferred tokens,
  evaluated by the proxy host against its own accounts with the local
  resolver's final phase. Rationale: the device's evaluated policy names the
  device's accounts, which are not the proxy host's; repositories still
  carry no personal labels (RAR-REQ2).
- **Q36. The device's policy narrows and is trusted as such.** _Resolved:_
  the token-authenticated device could already name any account, so the
  policy can only narrow what the token permits; the proxy refuses only on
  an empty intersection, with `disjoint-repository-llm-policy`, which never
  falls back to a direct launch.
- **Q37. Runtime switching and wait-out replay on the proxy.** _Resolved:_
  the local decision rule (`decide_rate_limit_action`) with the proxy host's
  threshold; a hold replays on the same account, a switch re-binds the
  capture session durably and replays; a park is carried out by the
  device's daemon on the proxy's `park` intent
  ([§ Runtime switching and wait-out](#runtime-switching-and-wait-out));
  named sessions never switch.
  _Amended by Q114 (2026-11-04):_ a park is taken only when no permitted
  alternate exists; with one, a wait-out the hold limit cannot serve
  switches instead.
- **Q38. Telemetry in memory until AL17.** _Resolved:_ the limit headers the
  proxy sees feed an in-memory limit book and a limit back-off used by
  selection and the switcher; nothing is persisted or reported yet.
- **Q94. A request rolls over every account it may use, once each.**
  _Resolved (2026-10-26, FC8):_ the fixed limit of four replays per request
  is replaced by the rule of
  [§ Runtime switching and wait-out](#runtime-switching-and-wait-out),
  "Roll-over bound": known-limited accounts are skipped without an upstream
  request (the session's own one too, before sending, when the decision rule
  would switch away from it), each account gets at most one attempt per
  request besides a wait-out hold, the attempts stay within one per account
  tried plus four holds, and when every permitted account is limited the
  agent's `429` names the earliest reset (in `Retry-After` and in the reset
  fields Claude Code and Codex show). Rationale: the four counted real upstream
  attempts, so a fleet with five or more accounts limited at once passed a
  `429` to the agent while a free account was left untried; a bound derived
  from the accounts tried still prevents a loop (an account whose mark
  expires mid-request cannot be tried twice), and the earliest reset is the
  soonest the agent's retry can be served.
- **Q95. A `401` marks an account unhealthy only when it persists or a
  second channel confirms it.** _Resolved (2026-10-27, operator decision;
  revises the single-`401` back-off of Q38/Q94):_ a provider `401` makes the
  account **suspect**; it becomes **unhealthy**, is excluded from selection
  and its sessions are switched only when `401`s keep coming for the
  persistence window (default 3 minutes, at least two of them, no gap longer
  than the window, no success between) or when Credential-Automation's
  account-page check confirms the failure. A suspect account keeps its
  sessions; the failing request alone is detoured once to a permitted
  alternate. A success, or a verification recorded after the `401`s began,
  heals the account. The device's local switcher follows the same rule
  ([§ Local mode](#local-mode)). The state and its evidence (since, count, window,
  class, second-channel result, why) are kept in the store's
  `account-health.json` and shown by `ah credentials status`
  ([§ Account health](#account-health)). Rationale: a single `401` is often
  transient (a token rotating under a request, a provider blip); moving
  sessions on it breaks their prompt caches and their affinity for nothing,
  while a credential that is really revoked keeps failing every request and
  is caught within the window. ☐ Operator questions: whether the detour of
  a suspect account's request is wanted (the alternative is passing the
  `401` to the agent), and the default thresholds (3 minutes, two `401`s).
- **Q98. An account known to be at a limit is never chosen while another is
  free; only a named account overrides; a limit met at start moves a local
  one-shot launch.** _Resolved (2026-10-28, fleet bug FC10; the three rules
  are the operator's requirements from the fleet report):_ in both modes, an
  account with a plan window reported at its limit and the reset still ahead
  is not selected while a permitted account is free; an account with no data
  is free. A configured default, a task hint, a continuation's affinity, this
  proxy's affinity record and the device's hint are preferences that yield to
  this rule; `--account` (step 1 here) does not. With every account at a
  limit, the one whose limit lifts first is chosen. Locally, a one-shot
  launch on a chosen account whose agent exits after meeting a limit on its
  first request is made again on the next account
  ([Credentials-Management.md § A limit met at start](Credentials-Management.md#a-limit-met-at-start));
  remote mode keeps Q94's roll-over, which already serves the request on a
  free account before the agent sees the `429`. Rationale: a host-home `ah claude
-- -p hi` started on an account `ah credentials status` showed at 100 %
  of its week while 19 others had no data, and failed; the scored policy
  read a spent quota as "no telemetry" and the tie fell to the most recently
  used account, which is the one that just spent its quota. Full rules:
  [Credentials-Management.md § Accounts known to be at a limit](Credentials-Management.md#accounts-known-to-be-at-a-limit).
  ☐ Operator questions: whether a re-made launch should also hide the
  refused attempt's own output (today Claude Code's "You've hit your weekly
  limit" is shown before the notice and the answer), and whether a launch
  that registered its own session row should be moved too (it is not yet).
- **Q114. A wait-out the agent's hold cannot serve switches when a
  permitted alternate exists.** _Resolved (2026-11-04, fleet issue
  [2026-11-04 a remote-mode Claude session met its 5-hour limit without a switch](../issues/2026-11-04-a-remote-mode-claude-session-met-its-5-hour-limit-without-a-switch-and-nothing-records-why.org);
  amends Q37 and the "wait out, park" rule):_ in `serve-remote`, a limit the
  decision rule would wait out (its reset at most $N$ away) is held on the
  account only when the request's holds plus $\Delta t$ fit the agent's hold
  limit (`client_hold_limit`). Otherwise the session switches to a permitted
  alternate: before sending when the account is already known to be limited
  (`known_limited`), on the provider's answer otherwise (`rate_limit`). The
  provider's `429` reaches the agent only when there is no permitted
  alternate, and every `429` passed on is counted by agent and cause
  ([Remote-LLM-Proxy.md § Switching counters](Remote-LLM-Proxy.md#switching-counters));
  the status document and `llm-api-proxy --version` name the build (its
  version, and its source commit when the build was given one), so an
  operator can tell a proxy host that predates a fix.
  A named session keeps Q37: it never switches. Local mode is unchanged.
  Rationale: RAR-REQ8's wait-out keeps the account's warm prompt cache for
  a wait the agent survives; a wait longer than the hold ends the agent's
  turn on the limit (Claude Code ends it) while free accounts sit idle,
  contradicting Q98's "remote mode keeps Q94's roll-over, which already
  serves the request on a free account before the agent sees the `429`". A
  cold prompt cache on the alternate costs less than a turn the agent
  abandons.
- **Q116. A fault body is classified on its decoded content.** _Resolved
  (2026-11-07, fleet issue
  [2026-11-07 an organization that disabled Claude Code subscription access](../issues/2026-11-07-an-organization-that-disabled-claude-code-subscription-access-strands-sessions-on-its-accounts.org),
  reopened):_ every decision read from a buffered fault body reads it
  decoded from its `Content-Encoding` (identity, `gzip`/`x-gzip`, `deflate`,
  `br`, `zstd`, and a stacked list undone in order), bounded at 64 KiB of
  decoded content; a body that does not decode or passes the bound
  recognises nothing and is passed on. The agent is passed the provider's
  bytes and headers unchanged; only a body the proxy rewrites is sent
  decoded, without `content-encoding`
  ([§ Fault bodies are read decoded](#fault-bodies-are-read-decoded)).
  Rationale: the agent's `Accept-Encoding` is forwarded (the proxy must not
  change what the agent negotiated), the proxy's HTTP client decodes only
  `gzip` (the one `reqwest` decompression feature built), and Anthropic
  compresses its errors with `br`; a
  classifier fed the raw bytes missed the organization refusal on every
  production request. Decoding only for the decision, rather than stripping
  `Accept-Encoding` upstream, leaves the agent's traffic as it was.
- **Q118. A session whose account leaves the pool moves to another
  account.** _Resolved (2026-11-08, decided by the fleet's main-manager,
  fleet issue
  [2026-11-08 a session bound to a removed account is refused until its agent is relaunched](../issues/2026-11-08-a-session-bound-to-a-removed-account-is-refused-until-its-agent-is-relaunched.org)):_
  when the account an unnamed session is bound to is removed from the proxy
  host's registry (`remote_proxy_account_not_found`) or not active
  (`remote_proxy_account_inactive`, including a credential another device
  now holds), the proxy re-binds the session, wherever it resolves the
  account (`CONNECT`, a connection whose session another switched, an auth
  host), to the account a new unnamed session of the agent would get under
  its policy without the lost one (a limited account allowed), and records
  `account_switched` with reason `account_removed` or `account_inactive`.
  With no account left it refuses `403` `remote_proxy_no_account`, naming
  the lost account. A named session is never moved (step 1, Q37). The
  device's relay passes on the proxy's refusal of its own capture-session
  request, and spaces those requests 10 s apart, doubling after each
  failure to at most 5 minutes
  ([LLM-Request-Capture.md LRC-REQ5](LLM-Request-Capture.md#lrc-req5)).
  Rationale: Q111 made these refusals final because retrying cannot change
  them until an operator acts; removing the account _is_ the operator's act,
  and an unnamed session was never tied to that account by anyone's choice,
  so the refusal is final for the binding, not the session. Before Q118
  every `CONNECT` of such a session was refused until its agent was
  relaunched (777 refusals over 4 sessions on 3 devices in the incident),
  because the unhealthy switch runs on a forwarded request and a removed
  account never reaches one. Doing it on the proxy rather than by relay
  re-registration covers relays already deployed, guest relays, held-login
  sessions (whose relay would refuse a new session bound to a login of
  another shape) and the in-tunnel and auth-host paths the relay cannot see.
  ☐ Planned: an open tunnel is closed as well. _Design choice, 2026-12-27._
- **Q119. A launch that continues a native conversation keeps its
  account.** _Resolved (2026-11-13, for RAR-REQ6; from the issue
  `issues/2026-11-13-a-launch-that-resumes-a-native-agent-session-gets-a-fresh-account-and-loses-its-prompt-cache.org`,
  resolved by the change that implements this decision and kept in git
  history):_ the proxy keys a second affinity record on the agent's
  own conversation id, read from each request's conversation header, and a
  capture-session request that names `continues_native_session` is bound to
  that record's account after the AH-session record and before the device's
  hint (step 2). The device reads the id from the operator's passthrough
  arguments; it sends nothing for a continuation that names no id
  (`--continue`, `--resume` without an id, `--last`). A continuation the
  proxy binds otherwise (no record yet, or the record's account limited or
  no longer permitted) is logged by the device at `warn`, naming the
  conversation, the account and the `selection_reason`. Rationale: a
  passthrough `--resume` or `--fork-session` starts a new AH session, so
  neither earlier key exists for it, and the device's own registry does not
  hold the remote account or the conversation id of a fleet launch (on the
  2026-11-13 fleet host none of 75 remote-mode rows had an
  `associated_account`). The proxy host chooses every remote-mode account
  and sees every request, so it is the one place that can tie the
  conversation to its account across devices. The conversation record
  outranks the device's hint because it follows the proxy's switches; a
  device-side `associated_account` lookup by conversation id is not used.
  The id is only a key: the record names an account the proxy host already
  holds, re-checked against the policy and the limit book like every other
  affinity step, so a forged or guessed id can at most choose among the
  accounts the device token could already name. The Manager's proxy-fed
  baseline relies on the order of the two: the proxy records a request's
  conversation when it observes the request, before its feed stage answers
  it, so a baseline none of whose turns reach the provider still records its
  account, and its forks land there
  ([Active-Proxy.md § Journal-feed turns](Active-Proxy.md#journal-feed-turns-manager-proxy-fed-baseline)).
- **Q128. An agy quota refusal holds a model group until the reset Google
  states.** _Resolved (2026-12-24, fleet issue
  [2026-12-24 an agy quota refusal holds the whole account](../issues/2026-12-24-an-agy-quota-refusal-holds-the-whole-account-for-five-minutes-instead-of-its-model-group-until-the-stated-reset.org)):_
  the limit book holds an agy account per model group (`gemini`,
  `third_party`) until the reset read from Google's error details, for at
  most 8 days, and for five minutes when none is stated ([§ Model groups](#model-groups)).
  Rationale: the two groups have separate quotas that can stay used up for
  days. A five-minute hold on the whole account expired and was renewed again
  and again, which moved sessions between two spent accounts and withheld the
  group that still had quota. An alternate held for no group is preferred and
  the session moves to it once; a request is detoured rather than re-bound
  only when every alternate is held for the other group, because a session
  that uses both groups would otherwise change accounts on every request. A model outside
  both groups keeps the five-minute hold on the whole account: guessing its
  group could withhold a usable group for days.
