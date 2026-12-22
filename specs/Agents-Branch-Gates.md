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

| Where                                                         | Checks                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| ------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Pre-commit (every commit)                                     | Formatting (rustfmt, prettier, nixfmt, shfmt, taplo), Markdown lint and spelling, license headers, hygiene checks (large files, CRLF, merge markers, path lengths), lock consistency (`cargo-lock-is-locked`, `cargo-sort`, WebUI dependency fingerprint, platform pin), milestone lint, clippy of the packages the commit touches and their dependents, the unit tests of a hook script when that script changes, and the agents-branch CI contract (no workflow runs on `agents`) with its mutation harness when anything under `.github/` or a file the contract reads changes. |
| Pre-push, every branch                                        | The checks of a pushed range that take seconds: the remote tip is current, the landing-queue registration, large files and CRLF over the pushed range, the platform pin, the WebUI dependency pin (a Nix evaluation, no build), migration release tags, and the agents-branch CI contract when the change reaches `.github/` or a file the contract reads.                                                                                                                                                                                                                         |
| Pre-push, unregistered branch or direct push to `agents`      | Also the whole-workspace clippy lint and the `sandbox-crates-musl` Nix check, each only when the push's own change (AGG-AREQ2) reaches what it checks. These pushes have no other gate before `agents`.                                                                                                                                                                                                                                                                                                                                                                            |
| Landing queue gate (its push of the merged batch to `agents`) | Everything above, over the batch: the whole-workspace lint and the musl check run here once per batch.                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| Promotion of `agents` to `dev`                                | The complete test suites (`just test-rust`, `just test-all`).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |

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

> **Status:** ☐ Proposed (2026-12-11; SEC-491, SEC-492, SEC-493). This part
> works with today's gate host and unit; isolating the gate from the
> queue's credentials (SEC-491) needs operator infrastructure and is a separate target.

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
`registered_at` is at or after the cutoff (once the ledger runs, its first-seen time; see
[Signed records](#signed-records-sec-820)) lands only if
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
`--enforce-unbound-since 2026-12-15T05:00:00Z`, at or before this
change's deploy (the deployer may move it earlier, never later than the
deploy; an earlier cutoff only enforces more); the template unit takes it
in `LAND_QUEUE_FLAGS`.
Unbound registrations written before the cutoff stay grandfathered (see
SEC-492); any that should stop landing are bound or expired first. When `--no-require-review` is removed from the unit (due 2027-01-08)
all of this is moot: everything is enforced, and only a reviewed sha lands.
`run` warns when it is still given on or after that date; nothing compares
the date otherwise.

Grandfathering keys on `registered_at`, which the registrant's client
writes. Once the signed-records ledger runs, the cutoff uses the
time the queue first saw a registration instead, seeded from `registered_at`
([Signed records](#signed-records-sec-820)). That is acceptable: every `register` (of any copy) rewrites it to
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

The separation of reviewer and registrant requires that registrations and
reviews be signed ([Signed records](#signed-records-sec-820), SEC-820).

`land_queue.py registrations` lists the active registrations, their last
known tip (from the queue's state, or `--ls-remote`), their review and the
invalid records, reading only; `--stale` keeps those without a reviewed sha, past their
expiry, or whose tip moved off it; `--expire <b>...` and `--expire-stale
--yes` set `state = "expired"` with `expired_by` and `expired_at`.

### Signed records (SEC-820)

> **Status:** ☐ Proposed (2026-12-15; SEC-820). Everything below is a
> target requirement (SEC-820).

This section makes the statements that the queue's decisions rest on
verifiable. A review binds a sha only when its reviewer signed it, a
registration counts only when its registrant signed it, and what the queue
itself has decided is held where only the queue writes.

**Precondition: SEC-491.** The ledger below, the `allowed_signers` path and
the signature stage are trusted only when no code but the queue's own runs
as the queue's account (SEC-491; see What remains): the gate runs under its
own uid; the queue's own code and environment start from outside the merge
checkout; the ledger is writable only by the queue's own account, which runs
only the queue; and the `allowed_signers` source is writable only by root.
Before the enforcing stages, signatures are advisory: the queue records,
verifies and reports them, and they decide nothing. The enforcing stages (Migration) start only after
SEC-491's isolation, and `run --require-signed new` or `all` refuses to start
unless the `allowed_signers` source is owned by root and not writable by the
queue's uid, and the queue was not started from a unit its own account can
edit.

**Before stage `new`.** Without the flag and at stage `record`, the ledger is
kept and applied only as an extra restriction: it can hold or refuse what
the unsigned rules above would land, and nothing is relaxed on its word.
Unsigned closes, `registrations --expire` and the operator's unsigned guard
release are accepted as they are today. Stage `record` may run from today's
unit.

**The queue's ledger.** The queue keeps the facts it must not take from the
store in a ledger that only it writes:

- each branch's `last_landed_*`, and each binding and guard it has seen;
- the registrations it has ended: each registration digest ended by an
  accepted close or by the queue's own expiry;
- for each branch and each kind of statement (registration, review, close),
  the newest signed time it has accepted (a high-water mark), and the time it
  first saw each statement;
- the list of grandfathered statements, frozen when the first enforcing stage
  starts, and the operator's signed approval of it.

The ledger's authoritative copy is the queue's state directory on the gate
host. The queue publishes each change to a ref of the store that only the
queue's GitHub App may push (`refs/heads/latest-queue`) before it acts on
that change, and keeps the digest of the last copy it published. When its
state directory is lost, it rebuilds it from that ref and holds every branch
until the operator confirms the rebuilt ledger. A readable ledger that has no
entry for a branch treats the branch as new. A ledger that is unreadable, or
whose copy does not match the digest the queue kept, holds every branch
(neither merged nor bounced) and alerts the operator. Missing ledger fields
are never treated as empty. Registrations and reviews are still read from
`latest`, but the queue accepts them only within what the ledger allows:

- a statement older than the high-water mark of its own kind on its branch
  is refused, and so is a registration whose digest the ledger has ended,
  so a record restored from the store's history cannot count again, while a
  pending review older than the registration that activates it still binds;
- a signed time more than 10 minutes ahead of the queue's clock is refused,
  and a review's `review_expires` is at most 72 hours after its
  `reviewed_at`. Signed times are the signer's word, so cutoffs (Migration,
  and `--enforce-unbound-since` once the ledger runs) use the time the queue
  first saw a statement. Records that exist when the ledger starts are
  seeded once with their recorded `registered_at` as their first-seen time,
  not the ledger's start, so the grandfathering of unbound registrations
  (SEC-492) keeps its meaning and ends on its own schedule. The seeding is a
  one-time step that the queue logs and `land-status` lists;
- a guard the ledger holds stays until a review that binds a sha and passes
  separation replaces it, or until the operator releases it (a signed
  release from stage `new`; before it, as today), whatever the store says;
- `last_landed_*` and the queue's own expiries come from the ledger only.

**What is signed.** Each statement is one payload under its own SSH
signature namespace. The payload format is versioned (`v1`), byte-exact, and
written by the tool, never by hand. Its rules:

- one `key=value` line per field, in a fixed order, ASCII only, lines ending
  in LF, including the last;
- every field present: an absent value is written as an empty value, never
  omitted;
- each field has a fixed character set (a handle's is the rule above), and a
  value with a control character, a newline or `=` is refused, so no value
  can add a field;
- shas in full lowercase 40-hex; times in RFC 3339 UTC ending in `Z`;
- every payload starts with `version`, `store`, `repo`, `target` (`agents`)
  and the branch. `store` is the store's URL in one canonical form:
  `https://`, a lowercase host, a lowercase path, and no userinfo, port,
  query, fragment, trailing `.git` or `/`. The tool refuses a store URL that
  carries a credential, so none is ever signed;
- the verifier rebuilds the payload with the repository and branch of the
  record's path, so a signature moved to another path does not verify;
- a digest of a statement is the SHA-256 of its payload bytes;
- the queue accepts only the versions it is configured for; any other
  version is unsigned. A later version retires `v1` through the same stages.

Handles are spelled as `allowed_signers` writes the principal, and compared
case-sensitively, as `ssh-keygen` matches principals. The signing tool writes
that canonical spelling into the record; the verifier rebuilds the payload
from the record's bytes, so a record whose handle is not the canonical
spelling does not verify. `allowed_signers` may not hold two principals that
differ only in case. The statements are:

- A registration (`agent-harbor-landing-registration`): `session`, `manager`,
  `registered_as`, `registered_at`, the remote tip it was registered at, its
  `--allow-unbound` and `--takeover` fields, and the digest of the review it
  activates (empty when none). The signer is the registrant. A registration
  that names a manager may be co-signed by that manager (see Separation).
- A review (`agent-harbor-landing-review`): the reviewed sha, the reviewer's
  handle, `reviewed_at`, `review_expires`, and the digest of the signed
  registration it binds. A review therefore binds exactly one registration
  statement: any re-registration, even one that changes no field, drops it,
  which is stricter than the unsigned rule above (that one drops a review
  only on a takeover, a re-activation, or a change of manager or
  registrant). A review of a branch with no active registration (`pending`)
  has an empty registration digest. It binds only when a registration signed
  later names that review's digest, and separation is checked then. A
  reviewer withdraws a review with a review statement whose sha is empty and
  which names the digest of the review it withdraws. Only the key that signed
  that review may sign it, or an operator key (recorded in the ledger). A
  withdrawal never lifts a guard: it voids only the binding it withdraws, so
  that sha is unreviewed again and lands only after a new review, whether or
  not review is required, while every guard holds exactly as if the
  withdrawn review had never been made. It advances the review mark.
- A close (`agent-harbor-landing-close`): the registration digest it ends,
  who ends it, and `closed_at`, written by `close` and by
  `registrations --expire` and `--expire-stale` (an expiry by a person). It
  counts only when signed by that registration's registrant or manager, or
  by an operator key. It ends the registration (the ledger records the
  digest), but it never releases a guard. From stage `new`, an unsigned
  change of `state` is not accepted.
- An operator statement (`agent-harbor-landing-operator`), signed by an
  operator key, with a time and the operator's handle: an approval of the
  frozen grandfather list (its digest), a guard release (the branch and the
  guard's sha), or the confirmation of a rebuilt ledger (its digest). The
  frozen list is encoded as one line per statement, `branch`, `sha` and
  expiry separated by tabs, sorted, ASCII and LF-terminated, and its digest
  is the SHA-256 of those bytes, so the operator can recompute what they
  approve. Frozen statements bind nothing until their approval verifies.

The queue's own expiries are ledger entries, not store statements.
`review`, `register` and `close` obtain signatures through an agent or a
custodian, never by reading the private key, and store each armored
signature beside its fields.

**Who holds a key.** A signature proves only that its key was used, so what
it says about the signer depends on where the key is held:

1. _A principal key_ belongs to one handle (a manager, landing-mgr, a review
   session). Only that principal's own OS account can use it, or only with a
   hardware token's touch. A signature with it proves that this principal
   made the statement, as far as the placement below holds. This is the
   tier that makes the separation of reviewer and registrant enforceable.
2. _A host key_ belongs to one host and is held by a key-custody broker
   (`specs/Sensitive-Store-Key-Custody.md`) that never releases it: a broker
   under its own uid, or a TPM-held key the served uid cannot reach directly.
   The broker builds each signature itself, only in this section's namespaces
   and only over a payload it has parsed as one of them, and the key is never
   added to any `authorized_keys`. Any process of the served uid can still
   obtain signatures over well-formed statements, which is why a host key
   proves only the host. A host-key signature
   proves only two things: the statement was made on that host, and not by a
   holder of the store's push credential acting off the fleet. It does not
   identify a session on that host.

The broker's signing operation does not exist yet: today the key-custody
crate signs only decisions, each after a person's check. Tier 2 needs it as
a delivery unit of SEC-820 with its own review, "SEC-820 tier-2 signer": an
unattended SSH signer under its own uid or with a TPM-held key, on Linux,
serving a compiled signing client in the store that `land_queue.py` invokes
(the custody broker pins compiled executables, not interpreted programs; that
unit's review settles the client). macOS and Windows are
deferred (SEC-761): a platform without a qualifying broker gets no tier-2
line, and no placeholder stands in for it.

**What the queue verifies.** The queue reads its own `allowed_signers`
source (`--allowed-signers <path>`, re-read at every round). Each line names
one key, the exact handles it may sign for, its namespaces, its tier,
whether it is an operator's key, and its validity window. From it the queue
derives the file it passes to `ssh-keygen -Y verify -I <handle> -n
<namespace>`, carrying only the options OpenSSH reads; the tier and operator
markings stay in the queue's source. The queue refuses any source line with
a principal containing `*`, `?`, `!` or `,`, with no namespaces, or marked
`cert-authority`, checks each handle's character set before passing it on,
and decides on `ssh-keygen`'s exit status only. A signature is verified at
the queue's current time, never at a time the record states, so removing a
key or closing its window ends every signature it made.

A statement counts as signed when its signature verifies, its key is allowed
for the handle and the namespace, and the ledger admits it. Otherwise it is
unsigned. Unsigned statements are treated by stage (see Migration):

- an unsigned review never binds once its stage enforces signing, but it
  still guards (only its sha lands), as a kept binding does;
- an unsigned registration lands nothing once its stage enforces signing,
  and its session and manager are not used for notices;
- an unsigned close or expiry, and an unsigned operator statement, count as
  they do today before stage `new`, and not from it;
- the queue reports each case once, and `land-status` and `registrations`
  show it as "unsigned" or "signature does not verify".

**Separation.** The queue refuses a review whose key is also allowed for the
registration's session, manager or registrant, and a review of a
registration whose registrant is not verified. The registrant exclusion
rests on a verified signer. The manager exclusion rests on one only when the
manager's own key signed the registration, as its registrant or as a
co-signer, and the session exclusion only when the session signed.
Otherwise they are names the registrant wrote, and excluding them stays
advisory: `land-status` and `registrations` show "manager not verified" or
"session not verified". At stage `all`, a registration whose registrant is a
session needs its manager's co-signature. A session that holds no key (a
cloud session) is protected by the registrant check, and by the manager
check only when its manager signed. The queue sees co-location only where one key is listed for
both sides; placement it cannot see is the operator's (below).

**Migration.** Each stage starts with `run --require-signed <stage>`; stages
`new` and `all` only from a unit the queue's account cannot edit (see the
precondition). When the first
enforcing stage starts, the queue freezes into the ledger the unsigned
statements it then accepts as grandfathered: each one's branch, sha and
expiry, the expiry capped at 72 hours after that start. It prints the frozen
list, which binds nothing until the operator's signed approval of it
verifies, and never re-reads it from the store.

1. _Record_ (`record`): `review`, `register` and `close` sign when they can.
   The queue verifies and reports, but decides nothing on signatures. It also
   counts the reviews the stage-2 rules would refuse from what
   `allowed_signers` shows (for example, a reviewer whose host key is also
   allowed for the registrant); co-location the file does not show it cannot
   count.
2. _Enforce new_ (`new`, only after SEC-491's isolation): any statement
   the frozen list does not hold must be signed. A frozen statement binds
   until its frozen expiry.
3. _Enforce all_ (`all`): only signed statements bind. An unsigned binding
   still guards.
4. _Principal keys:_ tier-2 lines leave `allowed_signers` handle by handle as
   principal keys arrive. A handle with no key left can no longer review.
   Removing a line also ends every live review its key signed, so the
   operator plans re-reviews for those branches first.

Rollback goes back one stage at a time (`all` to `new` to `record`). It
relaxes only the signature rules: the ledger (its marks, the ended
registrations, guards, `last_landed_*` and expiries) stays enforced, and
entering an enforcing stage again keeps the original frozen list. The queue
logs a rollback at start, publishes the stage in its lease, alerts while it
lasts, and `land-status` shows "SIGNATURES NOT REQUIRED" while it is below
`new`.

**What the operator provides.** Keys and their distribution are the
operator's, since credentials are operator-only:

- isolation (SEC-491), before stage `new`: the gate runs under its own uid,
  apart from the queue's account and token; the queue's own code and
  environment no longer start from the merge checkout; the ledger is
  writable only by the queue's own account and the `allowed_signers` source
  only by root, never by the gate's or a candidate's account; and the queue's unit and its flags
  (`--allowed-signers`, `--require-signed`) are not editable by the queue's
  account (a system unit, or flags read from a root-owned file);
- keys: for tier 2, one signing key per host, created inside a qualifying
  key-custody broker (its own uid or a TPM-held key), with the host's Yama
  `ptrace_scope` set as the custody spec requires; for tier 1, one key per
  reviewing principal, under that principal's own OS account or on a
  hardware token (a manager on a host with no qualifying broker, such as
  macOS today, needs a tier-1 key before stage `new`, or its new statements
  stop binding); the operator's own keys, marked as operator keys;
- the `allowed_signers` source on the gate host, owned by root and writable
  by neither the queue's account nor any agent, with a procedure to
  distribute it, to add, rotate and revoke a key, and a target time for
  acting on a revocation;
- placement, which the queue cannot check: each host-key line lists every
  handle that can run on that host; registrants, and the sessions they
  control, cannot run processes on a reviewer's host as the user its broker
  serves and have no root there; principal-key accounts cannot be reached
  from registrants' accounts; reviewers run on other hosts (tier 2) or OS
  accounts (tier 1) than the managers and registrants they review;
- the store: a ruleset with no bypass that admits only the queue's App to
  `latest-queue` and refuses its force-push and deletion, and the fleet's
  shared store credential without admin rights on the store;
- the queue's account on the gate host, which agents cannot use, holding the
  ledger.

**Implementation units.** Each is its own change, against this section:

- the payload codec and the signing client (`review`, `register`, `close`,
  `registrations --expire` and `--expire-stale`, operator statements);
- verification and separation in the queue, with the derived
  `allowed_signers` file;
- the ledger, its publication to `latest-queue`, and its rebuild;
- the migration stages and their visibility in the lease and `land-status`;
- "SEC-820 tier-2 signer": the key-custody broker's signing operation,
  Linux first, with its own review.

Each must show, by tests that fail without it:

- the codec's golden bytes per kind and version, and its refusals (a store
  URL with a credential among them);
- that a review whose key is also allowed for the registration's registrant,
  session or manager is refused; that a co-signed manager is excluded and a
  misnamed one is reported as not verified;
- that a signature moved to another path, registration, store or version
  fails; that a handle not in its canonical spelling does not verify;
- that a source line with a wildcard, `cert-authority` or no namespaces is
  refused; that a removed key's past signatures stop counting at the next
  round; that operator statements verify only from operator keys;
- that a signed time more than 10 minutes ahead is refused; that cutoffs use
  the first-seen time;
- that a store restored after a close, or after the queue's own expiry,
  does not re-activate the registration; that a withdrawal voids only its
  binding and lifts no guard (the withdrawn sha waits for a new review, and
  a push of another tip still waits, whether or not review is required);
  that only the review's own key or an operator key can withdraw it;
- that existing records are seeded once from their `registered_at`, and the
  seeding is logged and listed;
- that a missing, unreadable or lagging ledger holds and a new branch does
  not; that the frozen list binds nothing before its approval; that a
  rollback is visible and keeps the ledger;
- that `run --require-signed new` or `all` refuses to start without the
  precondition's checks;
- for the broker: that a client other than the served one, a malformed
  payload or another namespace is refused, and the key never leaves it.

**What this does not cover.** It authenticates who made a statement, not
whether the review was careful. A compromised principal account signs as
that principal until its key is revoked. Host keys do not separate the
sessions of one host. Unless the manager (or the session) signed, its
exclusion rests on the name the registrant wrote; the registrant itself is
verified, and co-location on one host is still caught through that host's
line.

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
  not stop the round (SEC-502).
- A lease heartbeat that is not a time no later than now plus the staleness
  allowance (`inf`, far-future, not a number) is stale, and an unexpected
  error in a round is logged, never a crash of the unit (SEC-503).
- A registered branch name is plain (`[A-Za-z0-9._/-]`), and the one line a
  notice types into a pane has no control, escape or bidi characters (SEC-505).
- `agents`, `dev`, `main`, `master`, `stable`, `live` and `release/*`, in
  any case, are never registered, the queue skips a record naming one, and
  the push hooks gate them whatever the store says (SEC-506).
- In a store whose history ever set `mode = "queue"` (or `'queue'`), or a shallow clone
  whose history cannot tell, a missing or unreadable setting is `queue`, not
  `direct` (SEC-507).
- A submodule a candidate adds is fetched only from the URL the checkout's
  configuration or the target's `.gitmodules` has for it, or one given with
  `--submodule-url`; otherwise, or when no single `.gitmodules` entry names
  its path, it bounces as `submodule-url` (SEC-508).

### What remains

- ☐ Target: the gate runs isolated from the queue's own push, environment
  and credentials, and the unit starts the queue's code from outside the
  merge checkout (SEC-491). This needs the operator infrastructure the
  isolation change depends on. `repro workspace lock`, which records the locks below a batch tip, is to run outside the queue's context too, with no access to its token (SEC-491).
- ☐ Target: hold refs are authenticated (SEC-504), and the pane a notice is
  typed into is not taken on the registrant's word (SEC-505).
