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
