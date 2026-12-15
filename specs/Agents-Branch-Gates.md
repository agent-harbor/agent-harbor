# Gates on the `agents` Branch

What the git hooks of this repository run before a commit and before a push
that lands on `agents`, and what they leave to the landing queue and to the
promotion of `agents` to `dev`. The hooks are declared in
`.pre-commit-config.yaml` and run by prek; how they are installed and how to
fix a failure is in
[docs/contributors/how-to-fix-pre-commit-issues.md](../docs/contributors/how-to-fix-pre-commit-issues.md).
The landing procedure is in [AGENTS.md](../AGENTS.md) § "Landing on `agents`".

The org-wide rules this applies are metacraft-dev-guidelines
`policies/branching-policy.md` (§ "`agents` Has No CI: Local Gates Only") and
`policies/agents-landing-queue.md`. codetracer-pm records the same decision
for the CodeTracer repositories in `spec/Working-with-the-CodeTracer-Repos.md`
(WCR-AREQ1, "The gates on `agents` are light").

## Authoritative Requirements

IDs in this document use the namespace `AGG` (`agents` Gates).

### AGG-AREQ1: The gates on `agents` are light

> **Status:** Approved by the operator, 2026-12-09 (relayed by
> agent-upgrades).

The operator decided this on 2026-12-09, in the main-manager session:

> "Per out [our] branching policy, the gates on the agents branch should be
> designed to be as lightweight as possible. In repos with high contention,
> we use a landing queue (the new test-certificates-landing-queue)."
>
> "I'm also pointing out that 2h gate on the agents branch is potentially
> not appropriate."

- **Outcome.** A commit, or a push of a branch to be landed on `agents`,
  finishes the checks it runs on the developer's host within a few minutes on
  a warm checkout of a loaded host, and within the time of a scoped build on
  a cold one. The local gate runs fast, path-scoped checks of the change being
  pushed: formatting, lint of the packages it touches, spec and link checks,
  lock-file consistency. Whole-workspace builds and lints, Nix builds of
  checks, and long test suites run in the landing queue's gate or at the
  promotion of `agents` to `dev`, never as a precondition of a push of a
  registered branch.
- **Rationale.** agent-harbor's `agents` is a high-contention branch: it took
  170 landings between 2026-12-06 and 2026-12-09. A gate slower than the time
  between landings lets nothing land, since every push the remote
  moved past reruns it, and a heavy gate run by every session at once
  exhausts the shared hosts. The landing queue runs the heavy checks once per
  batch on its gate host, which is the point of having one.
- **Observation.** The measured cost of each hook, per trigger, is in
  [Measured cost of the hooks](#measured-cost-of-the-hooks); a hook that runs
  a build or a whole-workspace lint on a push of a registered branch violates
  this requirement.

### AGG-AREQ2: A push is judged by its own change

The paths a pre-push hook reads as "what this push changes" are those the
pushed commit changes relative to its merge base with the `agents` branch of
the remote being pushed to, intersected with those prek reports for the push
(`PRE_COMMIT_FROM_REF...PRE_COMMIT_TO_REF`). A change the push carries only
because the branch merged `agents` (rule R2 of the landing queue) was gated
when it landed, and does not trigger a check again. In particular, a push
whose own change touches only documentation, specs, issues or milestone files
runs no build and no lint of Rust code.

- **Rationale.** After a landing, rule R2 has the session merge
  `origin/agents` into its branch, so the next push of that branch carries
  every change that landed since its last push. A path filter applied to that
  range fires on changes that are not the session's: on 2026-12-09 a
  documentation-only push from a session on nixos-ci-bare-003 matched the
  `sandbox-crates-musl` trigger through the `Cargo.lock` and crate changes it
  had merged, and its Nix build (the workspace's dependency graph for the
  musl target, and a hermetic WebUI build with its Yarn install) took the
  host's free disk from 32 GB to 20 GB at about 4 GB a minute.
- **Observation.** `scripts/test_light_gate.py`: a registered branch that
  merged a sandbox-crate change from `agents` and pushes a docs-only commit
  runs neither the musl build nor the whole-workspace lint, and an
  unregistered push of the same shape runs neither; the same pushes changing
  a sandbox crate themselves run them when unregistered.

### AGG-AREQ3: What the local gate runs, and what it leaves to the queue

| Where                                                         | Checks                                                                                                                                                                                                                                                                                                                                                                                                                 |
| ------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Pre-commit (every commit)                                     | Formatting (rustfmt, prettier, nixfmt, shfmt, taplo), Markdown lint and spelling, license headers, hygiene checks (large files, CRLF, merge markers, path lengths), lock consistency (`cargo-lock-is-locked`, `cargo-sort`, WebUI dependency fingerprint, platform pin), milestone lint, clippy of the packages the commit touches and their dependents, and the unit tests of a hook script when that script changes. |
| Pre-push, every branch                                        | The checks of a pushed range that take seconds: the remote tip is current, the landing-queue registration, large files and CRLF over the pushed range, the platform pin, the WebUI dependency pin (a Nix evaluation, no build), migration release tags.                                                                                                                                                                |
| Pre-push, unregistered branch or direct push to `agents`      | Also the whole-workspace clippy lint and the `sandbox-crates-musl` Nix check, each only when the push's own change (AGG-AREQ2) reaches what it checks. These pushes have no other gate before `agents`.                                                                                                                                                                                                                |
| Landing queue gate (its push of the merged batch to `agents`) | Everything above, over the batch: the whole-workspace lint and the musl check run here once per batch.                                                                                                                                                                                                                                                                                                                 |
| Promotion of `agents` to `dev`                                | The complete test suites (`just test-rust`, `just test-all`).                                                                                                                                                                                                                                                                                                                                                          |

A new pre-push hook that builds, lints the whole workspace or runs a test
suite skips a push of a registered branch, as `clippy-workspace` and
`sandbox-crates-musl` do, and states its measured cost where it is declared.

## Measured cost of the hooks

Measured on nixos-ci-bare-001 (32 threads, 62 GB, load average about 20) on
2026-12-09, at `agents` 70c8ada25b, with each hook run in a transient systemd
scope: wall time, peak memory of the scope, and the drop in free disk. The
incident range is a docs-only commit pushed over a branch tip of 184a0e87d6,
the `agents` of the previous morning: the range carries 567 files merged from
`agents`.

| Trigger                                                                          | Hooks that run                                                                                                                                                           | Wall                                                                                                        | Peak memory  | Disk                                                           |
| -------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------- | ------------ | -------------------------------------------------------------- |
| Entering the dev shell, once per hook run started outside it                     |                                                                                                                                                                          | 21 s                                                                                                        |              |                                                                |
| Commit of one Markdown file                                                      | 13 pre-commit hooks                                                                                                                                                      | 6 s                                                                                                         | 1.0 GB       | 0                                                              |
| Push of that commit over its own range                                           | 11 pre-push hooks; `clippy-workspace` decides to lint nothing                                                                                                            | 10 s (6.3 s of it the clippy decision)                                                                      | 0.2 GB       | 0                                                              |
| Push over the incident range, without the two hooks below                        | 11 pre-push hooks                                                                                                                                                        | 1.5 s                                                                                                       | 0.3 GB       | 0                                                              |
| The same push: `sandbox-crates-musl`, before AGG-AREQ2                           | Nix build of the check: 5 derivations, among them the hermetic WebUI build (Yarn install, Vite) and a non-incremental musl compile of the check's whole dependency graph | not admitted by RunQuota within 60 min on bare-001                                                          |              | about 4 GB a minute on nixos-ci-bare-003 (32 GB to 20 GB free) |
| The same push: `clippy-workspace`, unregistered, before AGG-AREQ2                | whole-workspace lint                                                                                                                                                     | 582 s on a warm target directory, up to about 30 min on a loaded host (`scripts/hooks/clippy-push-gate.py`) |              |                                                                |
| The same push, after AGG-AREQ2                                                   | both hooks decide to do nothing                                                                                                                                          | under 1 s each                                                                                              |              | 0                                                              |
| Commit of `.pre-commit-config.yaml`                                              | every `verify-*` hook suite                                                                                                                                              | about 20 min                                                                                                |              |                                                                |
| The landing queue's gate on nixos-ci-bare-004, 170 landings, 2026-12-06 to 12-09 | full pre-push gate over the merged batch                                                                                                                                 | median 8.8 min, 90th percentile 12.3 min, longest 16.6 min                                                  | 14 GiB lease |                                                                |

The musl check was rebuilt on almost every triggered push: its Nix source was
the whole Rust workspace and the WebUI bundle (`rustWorkspaceSource`,
nix/packages.nix), so any crate or WebUI change that landed on `agents` gave
it a new derivation. Its source is now the workspace without the bundle
(`rustWorkspaceSourceWithoutWebui`), since none of its crates embeds it.
Measured on gpu-server-001 on 2026-12-09 (load about 45), one build at a time,
the check alone:

| Build of `sandbox-crates-musl`              | With the WebUI bundle (8f44adc65e)                                      | Without it       |
| ------------------------------------------- | ----------------------------------------------------------------------- | ---------------- |
| Cold (derivations built)                    | 1189 s (6, among them the WebUI's three and the cargo vendor directory) | 747 s (1)        |
| Peak memory of all Nix builders on the host | 16.3 GB                                                                 | 11.1 GB          |
| Free disk lost during the build             | 13 GB                                                                   | 8 GB             |
| Warm (nothing to build)                     | 30 s                                                                    | 22 s             |
| After a WebUI-only change                   | 4 derivations rebuilt, the check among them                             | nothing to build |

The builders' memory includes other sessions' builds on the host.

## The landing queue's trust boundary

> **Status:** ☐ Proposed (2026-12-11; audit-mgr #491/#492/#493). This part
> works with today's gate host and unit; the gate's isolation from the
> queue's credentials (#491) needs operator infrastructure and is not in it.

Serves: [AGG-AREQ3](#agg-areq3-what-the-local-gate-runs-and-what-it-leaves-to-the-queue)
(the queue's gate is the batch's gate, and nothing lands that it did not
pass).

> **Decision Needed:** no authoritative requirement states the security
> outcome this design serves ("nothing lands that a reviewer did not bind,
> and the queue lands only what it merged"). It is proposed to the developer
> as an areq, not added here.

### A registration binds a reviewed sha

The review is the control that keeps a hostile change off `agents`; the gate
checks correctness, and a candidate's own hooks run inside it.

A registration names its registrant (`registered_as`: `register --as
<handle>`, by default its manager, else its session) and one reviewed
commit: `reviewed_sha`, `reviewed_by`, `reviewed_at`, `review_expires` and
who recorded it (`review_recorded_by`, `$USER@host`). After reviewing the
pushed tip, a reviewer runs

    python3 scripts/land_queue.py review --branch <b> --sha <full sha> --reviewer <their handle> [--expires-in-hours N]

as a step separate from `register`. The reviewer's handle is none of the
registered session, its manager and its registrant (compared without case
or surrounding space): another manager, or landing-mgr, reviews. Handles
are letters, digits and `._@:-`, at most 128 characters. `$USER@host` is no
principal (every session on a host shares it) and is only recorded. A
review holds for 24 h by default and 72 h at most, and is dated now: one
dated more than 10 minutes ahead of the queue's clock is refused. The queue lands a branch only when its tip is exactly the reviewed
sha, the review has not expired, and the record keeps these rules (it is
checked again on what the store holds, since any store writer could write
it by hand); any other tip waits, neither merged nor bounced. Its session
(and manager) is told once per tip, until the notice is delivered, with the
command to run, and
`land-status` lists it as "waiting for a review". The registration is read
again just before each push, after a lost race and in a split batch: a
review revoked meanwhile, a takeover, or a closed or expired registration
takes the candidate out, and the rest land without it. Review is required by
default; `run --no-require-review` turns it off for the transition, and the
queue logs it at start and `land-status` shows "REVIEW NOT REQUIRED":
unbound registered tips land without a review; a binding still guards.
In that mode a registration with no binding lands its tip as before, but a
binding is still a guard: where a reviewer bound sha X, only X lands, and
any other tip waits exactly as an unreviewed tip does when review is
required (told once, listed as "waiting for a review", neither merged nor
bounced). A binding guards even after its review expired, and X itself
still lands then: the expiry matters only when review is required, and
`land-status` shows such a binding as "expired, still guarding". A
re-registration that drops the review (a takeover, a re-activation after
`close` or an expiry, a change of manager or registrant) keeps its binding
as a guard (`kept_binding_sha`, `kept_binding_by`, `kept_binding_at`): while
review is not required only that sha lands until a new `review` binds one,
which clears the guard, and `register`, `land-status` and `registrations`
print "kept binding <sha> by <reviewer>: only it lands until a new review".
With review required the kept guard changes nothing. Both the round's
collection and the re-check before each push apply this rule, by exact sha.
For a registration with no binding and no kept one, `register` and `land-status` read the
mode from the queue's lease: with `review=off` they say "review not required
until 2027-01-08; a binding, if made, restricts landing to its sha" (the
date is `TRANSITION_ENDS` in `scripts/land_queue.py`, the day the unit drops
the flag); with a lease that requires reviews, "nothing lands until a
reviewer binds a sha"; with no readable lease, "no review bound: lands only
once a reviewer binds a sha while the queue requires reviews (land-status
shows the mode)".

**Bind before register.** In the transition, registering a branch whose
pushed tip no review bound made the queue land that tip at its next round,
unreviewed (the unbound landing of 2026-12-12). So `register` reads the branch's
tip on the remote (`--checkout <dir>`, default the current directory;
`--remote <name>`, default `origin`) and refuses, whatever the queue's
review mode, when that tip is not the sha the branch's record binds (its
`reviewed_sha`, else its `kept_binding_sha`), when the branch is not on the
remote (nothing to bind), or when the binding's reviewer would be the new
registration's session, manager or registrant. The refusal names the tip
(and the binding, when there is one), prints
`land_queue.py review --branch <b> --sha <tip> --reviewer <handle>`, and
recommends pushing work in progress to an unregistered `<b>-wip` first.
`register --allow-unbound` registers anyway: it warns, and the record keeps
`registered_unbound_by`, `registered_unbound_at` and `registered_unbound_tip`
(none when the branch was not on the remote), which `land-status` and
`registrations` show; a later registration of a bound tip clears them. A
binding whose reviewer is the new registration's session, manager or
registrant binds nothing, even with `--allow-unbound`: it never survives as
a live `reviewed_sha`, but it stays a guard (moved into `kept_binding_*`,
unless an older kept guard exists, which keeps guarding), so a hand-over to
the reviewer cannot lift it.

`register` runs on the registrant's host, so an older copy of
`land_queue.py` still registers an unbound tip without refusing or
recording it. The queue checks it too, from a cutoff the operator chooses:
`run --enforce-unbound-since <UTC time>` (or `all`). An active registration
with no binding (no `reviewed_sha`, no `kept_binding_sha`), or only one whose
reviewer is missing or is its own session, manager or registrant (such a
binding still narrows what lands), whose
`registered_at` is at or after the cutoff lands only if
`registered_unbound_by` is set, and only at `registered_unbound_tip`
(nothing when that is none); any other tip waits like an unreviewed one
(told once with the `review` command, listed as "waiting for a review",
neither merged nor bounced). Registrations written before the cutoff keep
the transition behaviour above; without the option the queue enforces
nothing (the behaviour before it). The queue logs the cutoff at start and
publishes it in its lease (`unbound_since=`), and `land-status` shows
"unbound registrations written since <t> land only when registered unbound,
at the recorded tip". Rollout: deploy on bare-004 together with this
change's landing. `scripts/land-queue.service` passes
`--enforce-unbound-since 2026-12-12T20:00:00Z`, the time of this landing
(the deployer may move it to the exact deploy time; an earlier cutoff only
enforces more); the template unit takes it in `LAND_QUEUE_FLAGS`.
Unbound registrations written before the cutoff stay grandfathered (see
SEC-492); any that should stop landing are bound or expired first. When `--no-require-review` is removed from the unit (due 2027-01-08)
all of this is moot: everything is enforced, and only a reviewed sha lands.
`run` warns when it is still given on or after that date; nothing compares
the date otherwise.

Grandfathering keys on `registered_at`, which the registrant's client
writes. That is acceptable: every `register` (of any copy) rewrites it to
the registrant's now, re-activations and takeovers included, so a session
cannot carry an old time through close and re-register, and an old copy's
re-registration lands after the cutoff without `registered_unbound_by`,
so it waits; a `registered_at` that does not parse counts as enforced.
The remaining gaps are recorded as SEC-492 and, for the shared credential,
SEC-820. `all` avoids the question.

To bind first, `review` of a branch with no active registration (none,
closed or expired) writes a record in state `pending` that holds only the
binding. The reviewer may not be the record's own session, manager or
registrant (for a closed or expired record, its last registration's), and
separation is checked again when the branch is registered, against that
registration. A review never erases a binding: one that replaces a binding
on a non-active record moves the old one into `kept_binding_*`, so a session
cannot close its registration and lift its guard. A kept guard that failed
the separation check (its reviewer was a principal of a registration it
guarded, as `register` found) is marked (`kept_binding_failed_separation_by`)
and never binds again, whoever registers the branch later: it still narrows
what lands to its sha, under `--enforce-unbound-since` it lands nothing that
was not registered unbound, and only a new `review` clears it. The queue never lands a pending
record: its collection, its re-check before each push and the pre-push
check act on `active` records only. `land-status` shows it as "pending:
bound, not registered", `registrations` lists it (stale once its review
expired), and `close` and `registrations --expire`/`--expire-stale` end it
like an active one. `register` of a pending record whose sha is the remote
tip keeps the binding (review, expiry and all: it never outlives its 72 h
when review is required); for an active record the takeover and the
manager or registrant change rules above still apply. A record's `state` is
one of `active`, `pending`, `closed` and `expired`; any other makes the
record invalid.

Deploying it: every existing registration has no review, so nothing lands
until a reviewer binds one per branch (`registrations --stale` lists them).
A registration of another session's active branch, or one that replaces its
manager, is refused unless `--takeover` is given, which records
`taken_over_from`, `taken_over_by` and `taken_over_at`; a takeover,
a re-activation and any change of manager or registrant drop the review. Every write to a
registration reads it inside the record store's compare-and-swap. A review
covers a submodule's pin only as tree content: the pointer, not the commits
it names.

A record whose fields have the wrong type or form (a branch that is a
number, a reviewed sha that is not a commit id, an unparseable time, a
protected name) is skipped: the queue tells the operator once, the other
branches land, and `registrations` and `land-status` list it as invalid. An
exception no round expects is alerted once and ends the process, which the
unit restarts.

The names in these records are not yet authenticated, so the separation of
reviewer and registrant is advisory until registrations and reviews are
signed ([Signed records](#signed-records-sec-820), SEC-820).

`land_queue.py registrations` lists the active registrations, their last
known tip (from the queue's state, or `--ls-remote`), their review and the
invalid records, reading only; `--stale` keeps those without a reviewed sha, past their
expiry, or whose tip moved off it; `--expire <b>...` and `--expire-stale
--yes` set `state = "expired"` with `expired_by` and `expired_at`.

### Signed records (SEC-820)

> **Status:** ☐ Proposed (2026-12-15; SEC-820). Nothing below is enforced
> yet. Until it is, the names in a record are not authenticated: see
> SEC-820.

This section makes the statements that the queue's decisions rest on
verifiable. A review binds a sha only when its reviewer signed it, a
registration counts only when its registrant signed it, and what the queue
itself has decided is held where only the queue writes.

**The queue's ledger.** The queue keeps the facts it must not take from the
store in a ledger that only it writes:

- each branch's `last_landed_*`, and each binding and guard it has seen;
- the queue's own expiries of registrations;
- for each branch and each kind of statement (registration, review, close),
  the newest signed time it has accepted (a high-water mark);
- the list of grandfathered statements, frozen when the first enforcement
  stage starts (see Migration).

The ledger's authoritative copy is the queue's state directory on the gate
host. The queue publishes it to a ref of the store that only the queue's
GitHub App may push (`refs/heads/latest-queue`), and rebuilds its state
directory from that ref when the directory is lost. When the ledger is
missing or unreadable for a branch, the queue holds that branch (neither
merged nor bounced) and alerts the operator. It never treats missing ledger
fields as empty. Registrations and reviews are still read from `latest`, but
the queue accepts them only within what the ledger allows:

- a statement older than the high-water mark of its own kind on its branch
  is refused, so a record restored from the store's history cannot count
  again, while a pending review older than the registration that activates
  it still binds;
- a signed time more than 10 minutes ahead of the queue's clock is refused,
  and a review's `review_expires` is at most 72 hours after its
  `reviewed_at`, so no statement can hold a mark far in the future;
- a guard the ledger holds stays until a review that passes separation
  replaces it, or until the operator releases it
  (`land_queue.py guards --release <branch>`, signed by a handle that
  `allowed_signers` lists as an operator), whatever the store says;
- `last_landed_*` and the queue's own expiries come from the ledger only.

**What is signed.** Each statement is one payload under its own SSH
signature namespace. The payload format is versioned (`v1`), byte-exact, and
written by the tool, never by hand: one `key=value` line per field, in a
fixed order, UTF-8 encoded, full lowercase 40-hex shas, and RFC 3339 UTC
times ending in `Z`. Each field has a fixed character set (a handle's is the
rule above); a value with a control character, a newline or `=` is refused,
so no value can add a field. Every payload starts with `version`, `store`
(the store's URL in one canonical form: `https://`, lowercase host, no
trailing `.git` or `/`), `repo` and `target` (`agents`). The repository and
branch come from the record's path, not from fields inside it.

- A registration (`agent-harbor-landing-registration`): the branch,
  `session`, `manager`, `registered_as`, `registered_at`, the remote tip it
  was registered at, its `--allow-unbound` and `--takeover` fields, and the
  digest of the review it activates, if any. The signer is the registrant.
- A review (`agent-harbor-landing-review`): the branch, the reviewed sha, the
  reviewer's handle, `reviewed_at`, `review_expires`, and the digest of the
  signed registration payload it binds. A review therefore binds exactly one
  registration statement: any re-registration, even one that changes no
  field, drops it, which is stricter than the unsigned rule above (that one
  drops a review only on a takeover, a re-activation, or a change of manager
  or registrant). A review of a branch with no active registration
  (`pending`) names no registration digest. It binds only when a
  registration signed later names that review's digest, and separation is
  checked then, against the verified signers of both.
- A close or expiry by a person (`agent-harbor-landing-close`): the branch,
  the registration digest it ends, and who ends it. It counts only when
  signed by that registration's registrant or manager, or by a handle that
  `allowed_signers` lists as an operator. It ends the registration, but it
  never releases a guard. An unsigned change of `state` is not accepted. The
  queue's own expiries are ledger entries, not store statements.

`review`, `register` and `close` obtain signatures through an agent or a
custodian, never by reading the private key. They store each armored
signature beside its fields.

**Who holds a key.** A signature proves only that its key was used, so what
it says about the signer depends on where the key is held. `allowed_signers`
records each key's tier:

1. _A principal key_ belongs to one handle (a manager, landing-mgr, a review
   session). Only that principal's own OS account can use it, or only with a
   hardware token's touch. A signature with it proves that this principal
   made the statement. This is the tier that makes the separation of
   reviewer and registrant enforceable.
2. _A host key_ belongs to one host and is held by that host's key-custody
   broker (`specs/Sensitive-Store-Key-Custody.md`). The broker never
   releases the key and builds each signature itself, only in this section's
   namespaces and only over a payload it has parsed as one of them. The key
   is never added to any `authorized_keys`. A host-key signature proves only
   two things: the statement was made on that host, and not by a holder of
   the store's push credential acting off the fleet. It does not identify a
   session on that host.

**What the queue verifies.** The gate host holds `allowed_signers`
(`--allowed-signers <path>`, re-read at every round). Each line names one
key, the exact handles it may sign for (no patterns), its namespaces
(required), its tier, whether it is an operator's key, and its validity
window. The queue refuses any line
with a wildcard principal or with no namespaces, and checks each handle's
character set before passing it to `ssh-keygen -Y verify -I <handle> -n
<namespace>`. A signature is verified at the queue's current time, never at
a time the record states, so removing a key or closing its window ends every
signature it made.

A statement counts as signed when its signature verifies, its key is allowed
for the handle and the namespace, and the ledger admits it. Otherwise it is
unsigned. Unsigned statements are treated by stage (see Migration):

- an unsigned review never binds once its stage enforces signing, but it
  still guards (only its sha lands), as a kept binding does;
- an unsigned registration lands nothing once its stage enforces signing,
  and its session and manager are not used for notices;
- the queue reports each case once, and `land-status` and `registrations`
  show it as "unsigned" or "signature does not verify".

Separation is decided on verified signers, never on the names a record
carries. A review binds only when the registration it names is signed, and
when no key that signed the review is also allowed for that registration's
session, manager or registrant. A registration whose registrant is not
verified fails separation.

**Migration.** Each stage starts with `run --require-signed <stage>`. When the
first enforcing stage starts, the queue freezes into the ledger the unsigned
statements it then accepts as grandfathered: each one's branch, sha and
expiry, the expiry capped at 72 hours after that start. It prints the frozen
list for the operator to approve and never re-reads it from the store.

1. _Record_ (`record`): `review`, `register` and `close` sign when they can.
   The queue verifies and reports, but decides nothing on signatures. It
   also counts the reviews that would stop binding under stage 2 (for
   example, a reviewer whose host key is also allowed for the registrant),
   so that the operator can place reviewers before enforcing.
2. _Enforce new_ (`new`): any statement the frozen list does not hold must be
   signed. A frozen statement binds until its frozen expiry.
3. _Enforce all_ (`all`): only signed statements bind. An unsigned binding
   still guards.
4. _Principal keys:_ tier-2 lines leave `allowed_signers` handle by handle as
   principal keys arrive. A handle with no key left can no longer review.
   Removing a line also ends every live review its key signed, so the
   operator plans re-reviews for those branches first.

Rollback is removing the flag. It relaxes only the signature rules: the
ledger (its high-water marks, guards, `last_landed_*` and expiries) stays
enforced, and entering an enforcing stage again keeps the original frozen
list. Signatures made meanwhile stay valid.

**What the operator provides.** Keys and their distribution are the
operator's, since credentials are operator-only:

- keys: for tier 2, one signing key per host, created inside that host's
  key-custody broker, with the broker's signing operation enabled and the
  host's Yama `ptrace_scope` set as the custody spec requires; for tier 1,
  one key per reviewing principal, under that principal's own OS account or
  on a hardware token;
- `allowed_signers` on the gate host, owned by root and writable by neither
  the queue's account nor any agent, with a procedure to distribute it, to
  add, rotate and revoke a key, and a target time for acting on a revocation;
- placement: reviewers run on hosts (tier 2) or OS accounts (tier 1) other
  than those of the managers and registrants they review. Otherwise a review
  binds nothing;
- the store: a ruleset with no bypass that admits only the queue's App to
  `latest-queue`, and the fleet's shared store credential without admin
  rights on the store;
- the queue's account on the gate host, which agents cannot use, holding
  the ledger;
- the operator's own keys, marked as operator keys in `allowed_signers`, for
  approving the frozen list, ending registrations and releasing guards.

**What this does not cover.** It authenticates who made a statement, not
whether the review was careful. A compromised principal account signs as
that principal until its key is revoked. Host keys do not separate the
sessions of one host.

### What the queue pushes

Before each gate push the queue checks that the tip is exactly the base plus
the merged snapshots: each merge's first parent is the previous merge (the
first one's, the base), its second the candidate's reviewed sha, it has no
other, and its tree is the one `git merge-tree` derives from those two from
the object store alone, with its first parent's attributes (`--attr-source`).
Otherwise nothing is pushed, the candidate whose merge differs bounces
(`unverified-merge`), and the others are merged and gated again without it;
the queue does not pause. A `merge-tree` that gives no verdict (an exit
other than 0 or 1) is the queue's own error (`merge_tree_failed`): it pauses
and alerts, and bounces no one. `run` refuses a git older than 2.40, whose
`merge-tree` lacks `--attr-source`.

It also checks that the push runs reprobuild's managed pre-push hook: the
hook git resolves is `<git dir>/hooks/pre-push` (`core.hooksPath` unset or
naming that directory, as git reads it in the push's own environment), a
regular executable file with the dispatcher's marker, the files it runs
(`pre-push.repro-managed`, `pre-push.repro-local`) regular files, and, when
the operator pins one with `--managed-hook-sha256`, the digest of all three
that `land_queue.py hook-digest --checkout <dir>` prints. Deploy
precondition: `core.hooksPath` is unset for the queue's user on the gate
host, in its global configuration too (home-manager's `programs.git`
included); otherwise every gate push is refused (`managed_hook_unverified`). Otherwise nothing is pushed and the operator is alerted
(`managed_hook_unverified`). Without a pin a change of the hook's hash is
logged and counted (`landing_hook_changed_total`), since repro reinstalls
the hook. This proves the gate's configuration, not that a hostile tree was
gated: the candidate's own hooks run inside the managed one.

### The queue's other inputs

What a store writer or a candidate can put in front of the queue is read as
data, never followed or obeyed:

- The record store's refresh, the registration listing, a registration's
  and a bounce's read, and the bounce and registration writes never go
  through a symlink a store commit left. A
  record that does not parse is skipped and the operator told once; it does
  not stop the round (audit #502).
- A lease heartbeat that is not a time no later than now plus the staleness
  allowance (`inf`, far-future, not a number) is stale, and an unexpected
  error in a round is logged, never a crash of the unit (#503).
- A registered branch name is plain (`[A-Za-z0-9._/-]`), and the one line a
  notice types into a pane has no control, escape or bidi characters (#505).
- `agents`, `dev`, `main`, `master`, `stable`, `live` and `release/*`, in
  any case, are never registered, the queue skips a record naming one, and
  the push hooks gate them whatever the store says (#506).
- In a store whose history ever set `mode = "queue"` (or `'queue'`), or a shallow clone
  whose history cannot tell, a missing or unreadable setting is `queue`, not
  `direct` (#507).
- A submodule a candidate adds is fetched only from the URL the checkout's
  configuration or the target's `.gitmodules` has for it, or one given with
  `--submodule-url`; otherwise, or when no single `.gitmodules` entry names
  its path, it bounces as `submodule-url` (#508).

### What remains

- The gate is still the pre-push hook of the queue's own push, from its merge
  checkout, with the queue's environment and the App's token (#491), and the
  unit still starts the queue's code from that checkout. Separating them
  needs the operator infrastructure the isolation change depends on.
- `repro workspace lock`, the lock records below a batch tip, runs in the
  queue's context over the batch's `repro.nim` and `repro.lock`.
- Hold refs are unauthenticated (#504); which pane a notice is typed into is
  still the registrant's word (#505).
