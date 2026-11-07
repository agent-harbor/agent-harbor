# Branching Policy

This document defines the canonical branch names and branch responsibilities for
Metacraft Labs repositories by repository class.

> **Status:** In Progress - canonical policy for new repositories; existing
> repositories may still be migrating from earlier `main`- or `master`-based
> workflows.

---

## Repository Classes

| Repository class | Canonical branch model | Examples |
| ---------------- | ---------------------- | -------- |
| Product repositories | `stable`, `dev`, optional `staging` / `staging-*`, optional `agents`, optional `live-marketing-website` / `live-docs` | Product applications, product libraries, recorders, deployment repos. |
| Specification & workspace-root repositories | Single `latest` branch | Shared policy, specification, roadmap (`*-pm`), and workspace-root (`repro-workspace`) repos. |
| Infrastructure repositories | Single `live` branch | Infra-as-code, deployment control planes, operational configuration repos. |
| Product-adapted third-party forks | Product-named adaptation branch, such as `codetracer` | Forks of upstream third-party repos adapted for a Metacraft product. |

A repository must document which class it belongs to when the branch model is not
obvious from the repository name or purpose.

Which repositories are specification repositories, and why specifications and
plans are kept out of the repositories they govern in the first place, is settled
by [project-management-repositories.md](./project-management-repositories.md).
The short form: the single-`latest`-branch model below is for repositories whose
artifacts are always-latest rather than versioned with a product release (`*-pm`
repos, shared-policy repos, and the workspace root repository `repro-workspace`,
whose `repro.nim` is scoped strictly to linting/validating the workspace repo
itself rather than inner-repo build toolchains).

## Mainline Branch

Throughout this and the other Metacraft policies, the **mainline branch** is the
single branch into which completed work is merged and from which a repository's
current integrated state is taken. It is the standing target of "push your
completed changes," and the branch contributors and agents pull to get the
current baseline. Every repository has exactly one mainline branch, determined by
its repository class:

| Repository class | Mainline branch |
| ---------------- | --------------- |
| Product repositories | `dev` |
| Specification repositories | `latest` |
| Infrastructure repositories | `live` |
| Product-adapted third-party forks | the product-named branch (e.g. `codetracer`) |

For product repositories the mainline branch is `dev`, not `stable`. `stable`
carries the last released commit; `dev` is where completed development work is
integrated. Completed work reaches `stable` only by promotion from the mainline
through the [Normal Change Flow](#normal-change-flow). For specification and
infrastructure repositories the mainline (`latest` / `live`) is also the GitHub
default branch, since those classes do not separate development from release.

## Workspace Manifest Branches

A workspace fragment declares the repository's **mainline**, independently of
where agents land work: `dev` for products, `latest` for specification repos,
`live` for infrastructure, and the product-named branch for adapted forks.
Third-party upstreams declare their own branch explicitly. These values remain
explicit manifest data; tools must not infer them from the repository class.
The [branch-role design](../../reprobuild-pm/spec/Workspace-Branch-Roles.md)
separately names a product's `agents` branch as its `unstable` role, without
changing its `dev` mainline.

`repro ws pull` converges to the manifest revision, so it can move a checkout
from `agents` to `dev` even while newer integrated work exists only on `agents`.
Before changing an existing checkout's branch attachment, it must warn on stderr,
naming the repository, current branch (or detached HEAD), and target branch. The
warning must explain that the selected revision may omit work on the current
branch, and recommend `repro sync` to update while retaining that branch. This
applies to forced runs too; it does not replace the work-loss gate.
Use `repro sync` when updating the branch you are already working on.

Committed locks record the revisions actually selected for the build, including
their published refs. A product dependency's lock ref may therefore be `agents`
while its manifest mainline remains `dev`; those fields answer different
questions and need not match.

## Agent Landing Branch

Where an autonomous agent pushes completed work:

| Repository class | Agent landing branch |
| ---------------- | -------------------- |
| Product repositories | `agents` |
| All other classes | the mainline |

Only product repositories may have an `agents` branch. In specification,
infrastructure and product-adapted fork repositories, `agents` and
`agents-to-dev-*` are **forbidden branch names** (`forbiddenBranches` in
[`branch-protection-policy.json`](./branch-protection-policy.json), *operator
decision 2026-09-30*): a ruleset refuses to create or update them, with no
bypass. Push agent work to the mainline there. Deletion is left open, so a stray
branch can still be removed; delete it once whatever it holds is on the mainline.

`agents` exists because product repositories are the only class where several
hands edit the same modules at once, so they must integrate continuously. Land on
it **directly and often, never through a pull request** — a PR per landing holds
the work outside the shared branch for as long as review takes, which is the
divergence it exists to prevent. Review happens at promotion into `dev`, once
the integrated state is stabilised on an `agents-to-dev-<YYYY-MM-DD>` branch (see
[How To Promote `agents` to `dev`](./how-to-promote-agents-to-dev.md)).

In a product repository, an agent's feature or fix branch (`codex/*`,
`claude/*`, …) lands on `agents`, by a push or a merge into it, **not** through
a pull request into `dev`. `dev` receives only the `agents-to-dev-<date>`
promotion pull request, plus a rare urgent hotfix pull request that then flows
back to `agents`. *Transitional (2026-09-30): pull requests already open
against `dev` on 2026-09-30 are grandfathered and land normally; new work goes
to `agents`.*

Everywhere else there is nothing to integrate with first: an infrastructure
change is a discrete correction that CI applies from `live`, and text has no
runtime. Short-lived feature branches are still normal in those repos — they are
how a rehearsal gets developed before the change lands.

The test is never "is this an agent?" but "is somebody else editing this now?"

A refused push means the target is wrong, not that a bypass is needed. `live` is
protected: reach it through a short-lived branch and a PR. Never force-push a
shared branch.

## Product Repository Branches

Product repositories must reserve these branch names. A repository may document a
temporary exception during migration, but it must not reuse these names for
unrelated purposes.

| Branch | Required | Purpose | Expected state |
| ------ | -------- | ------- | -------------- |
| `stable` | Yes | GitHub default branch. Carries the last stable release. | Release-quality, protected, suitable for users and downstream consumers. |
| `dev` | Yes | Primary development integration branch and default base for new feature branches. | All required CI checks are expected to pass. |
| `staging` | Deployable repos | Deployment branch for public or company-internal staging environments. | Deployable through CI; may be ahead of `stable` but should remain operational. |
| `staging-*` | Deployable repos | Additional named staging deployment branches, such as `staging-public` or `staging-partner`. | Same as `staging`, scoped to the named audience or environment. |
| `agents` | As needed | Shared high-churn integration branch for concurrent agent work in overlapping areas. | May be temporarily unstable, but must be stabilized before merging to `dev`. |
| `agents-to-dev-<YYYY-MM-DD>` | While a promotion is in progress | Stabilisation branch for one `agents` → `dev` promotion, cut once from `agents`; the date is its creation day in UTC. At most one is open at a time. | Short-lived and unprotected (no required pull request, no required checks, direct push, deletion allowed). Merge-only: never rebased or force-pushed. No CI on push; CI runs only on its pull request into `dev`. Deleted after it lands. See [How To Promote `agents` to `dev`](./how-to-promote-agents-to-dev.md). |
| `live-marketing-website` | Product repos with an embedded marketing website | Direct-push publication branch for the product's online marketing website. | Unprotected (direct fast-forward push from `agents` or `dev` allowed). Triggers only the lightweight website build and production deployment workflow, bypassing full product code gates. |
| `live-docs` | Product repos with an embedded docs site or public docs mirror | Direct-push publication branch for the product's online documentation site and public documentation (`README.md`, `docs/`, `llms.txt`) mirrors. | Unprotected (direct fast-forward push from `agents` or `dev` allowed). Triggers only the lightweight documentation build, production deployment, and public-repo doc-sync workflows, bypassing full product code gates. |

Product repositories without deployable software do not need active `staging`
branches, but they must leave the `staging` and `staging-*` namespace available
for future deployment use.

## Product Branch Semantics

### `stable`

- `stable` is the default branch on GitHub.
- `stable` represents the latest stable release, not ongoing development.
- Release tags should point at commits reachable from `stable`.
- Direct pushes to `stable` should be disabled except for tightly controlled
  release automation.
- Hotfixes may branch from `stable`, and the resulting fix must reach `dev` by
  **merge**, not by cherry-pick — see
  [Reconciling Divergent Branches](#reconciling-divergent-branches). Cherry-pick
  only when a merge is genuinely not possible, and record why.

### `dev`

- `dev` is the starting point for normal feature branches.
- Pull requests for ordinary development should target `dev`.
- Required CI checks must pass before changes merge into `dev`.
- `dev` should be safe for developers and agents to pull as the current
  integration baseline.
- `dev` receives few pull requests: the `agents-to-dev-<date>` promotion, and
  the rare urgent hotfix (*2026-09-30*). Feature work lands on `agents`.
- A pull request lands on `dev` once its required checks are green **on a
  branch that is up to date with `dev`** (strict), with a **merge commit**:
  `gh pr merge --merge`, or `gh pr merge --auto --merge` to arm it. The checks
  ran on the merge of the current `dev` with the pull request, and the landed
  merge commit has exactly that tree. See
  [Landing on PR-Gated Mainlines](#landing-on-pr-gated-mainlines).
- The reviewed commits stay on `dev` unchanged as the merge commit's second
  parent. A merge commit also keeps the pull request as a single integration
  unit in the first-parent history.
- When investigating regressions on `dev`, bisect the first-parent merge history
  first, then bisect within the culprit pull request's commits. Over a range
  that was fast-forwarded, there is no first-parent shortcut: bisect the
  commits directly.

### `staging` and `staging-*`

- `staging` branches are deployment branches, not general development branches.
- CI workflows may deploy these branches to public, customer-visible,
  partner-visible, or company-internal environments.
- `staging-*` names must be lowercase and hyphen-separated.
- A `staging-*` suffix should identify the audience or environment, not the
  implementation detail. Examples: `staging-public`, `staging-internal`,
  `staging-partner`.
- Staging branches should be promoted from `dev` or from a release candidate
  branch. They should not accumulate unrelated long-lived work.

### `agents`

- `agents` is for short periods where multiple agents or developers are working
  in adjacent areas and need frequent integration.
- Participants may push and pull this branch frequently to reduce conflict drift.
- Work on this branch should use small commits and regular synchronization.
- **No CI runs on `agents`** (*operator decision 2026-09-29*; it supersedes
  the earlier minimal "lightweight lint" CI). Quality gates on `agents` are
  local: the repository's pre-commit checks, run on the machine that made the
  commit, and enforced at push time by reprobuild's pre-receive gate. See
  [`agents` Has No CI: Local Gates Only](#agents-has-no-ci-local-gates-only).
- `agents` reaches `dev` only through a stabilisation branch
  `agents-to-dev-<YYYY-MM-DD>`, cut once from `agents` and fixed until the
  full suite passes locally. See
  [The `agents` → `dev` → `stable` Promotion Workflow](#the-agents--dev--stable-promotion-workflow)
  and the procedure in
  [How To Promote `agents` to `dev`](./how-to-promote-agents-to-dev.md).
- **A pull request is not opened after every push to `agents`.** Pushes to
  `agents` are the ordinary unit of work and there are many of them. The pull
  request into `dev` is a **stabilization event**, not a per-push step, and
  opening one per push defeats the purpose of having a shared integration
  branch — it puts every intermediate, knowingly-unstable state in front of the
  `dev` gate.
- **The pull request is opened by whoever is stabilizing `agents`** — an agent
  or developer working on the integrated state as such, on the open
  `agents-to-dev-<date>` branch, who has obtained a build that passes all
  tests. It is not the responsibility of each contributor
  who pushed a commit. A contributor who pushes to `agents` and stops there has
  done the right thing and is not waiting on a PR of their own.
- Corollary for agents operating under a standing "skip pull requests"
  instruction: that instruction applies to **spec** `latest`, which policy makes
  direct-push. It does not licence a direct push to `dev`, `stable` or `live`.
  Push to `agents` and let stabilization promote it. *Added 2026-09-25 after an
  agent read "push to `agents`, then PR" as a per-push obligation and a second
  pushed a product mainline directly under a skip-PRs instruction scoped to spec
  repos.*
- Immediately after a promotion lands, **merge `dev` back into `agents`**
  (a merge, not a reset: `agents` has normally moved on meanwhile), so the
  stabilisation fixes reach `agents`. If `agents` is then broken, a new
  stabilisation effort begins with a new dated branch.
- The operator may instead **retire** a stabilisation that has not landed:
  merge it into `agents`, close its pull request, delete it, and cut a fresh
  dated branch later. See
  [Retiring an In-Flight Stabilisation](#retiring-an-in-flight-stabilisation).

### Dedicated Online-Resource Publication Branches (`live-marketing-website` and `live-docs`)

When a product repository co-hosts its marketing website (for example,
`apps/<product-domain>/`) or user-facing documentation site (for example,
`apps/docs.<product-domain>/`, `docs/`, `README.md`, `llms.txt`, and
`llms-full.txt`) alongside product source code, publishing copy, documentation,
or website updates must not be blocked on merging code into `dev` or `stable`,
which carry strict, multi-hour build and test gates.

Product repositories with embedded online resources reserve two dedicated
publication branches:

- `live-marketing-website` — publishes the embedded marketing website to its
  production hosting target (such as Cloudflare Pages).
- `live-docs` — publishes the embedded documentation site to its production
  hosting target and triggers public-repository documentation mirror syncs
  (`README.md`, `docs/`, `llms.txt`, `llms-full.txt`, and shared agent
  libraries).

Rules for online-resource publication branches:

- **Direct fast-forward push from `agents` or `dev`.** Both branches are
  unprotected direct-push branches. Contributors and agents commit content
  changes on `agents` (or `dev`) first, then fast-forward push that commit to
  the corresponding publication branch:

  ```bash
  git push origin agents:live-marketing-website
  git push origin agents:live-docs
  ```

- **Lightweight deployment CI only.** Workflows triggered by pushes to
  `live-marketing-website` or `live-docs` must build and deploy only the static
  website, documentation site, or public documentation mirrors. They must never
  trigger the full product compiler, test, or binary release pipelines.
- **No divergent content-only commits.** Every commit pushed to
  `live-marketing-website` or `live-docs` must already live on `agents` or
  `dev` so the publication branches stay fast-forwardable from the active
  development branch and never fork into isolated content histories.

## Normal Change Flow

1. Create feature branches from `dev` (or from `agents`, when the work
   depends on something only `agents` has).
2. Land feature branches on `agents` (see
   [Agent Landing Branch](#agent-landing-branch)). They reach `dev` with the
   next promotion, through an `agents-to-dev-<date>` stabilisation branch and
   its single pull request (see
   [How To Promote `agents` to `dev`](./how-to-promote-agents-to-dev.md)). A
   change in a product repository that has no `agents` branch, and an urgent
   hotfix, land on `dev` through their own pull request (an agent creates
   `agents` from `dev` instead of opening one), as described in
   [Landing on PR-Gated Mainlines](#landing-on-pr-gated-mainlines).
3. Promote selected `dev` commits to `staging` or `staging-*` for deployment
   validation.
4. Promote a validated release commit to `stable`.
5. Tag releases from commits reachable from `stable`.

## Landing Changes: Prefer a Fast-Forward Push

> **Status:** ✓ Policy in effect for branches that are **not** PR-gated | ❌ No
> longer the landing method for PR-gated mainlines (`dev`, `stable`, `live`),
> which land by a merge commit on an up-to-date branch (*2026-09-30*) — see
> [Landing on PR-Gated Mainlines](#landing-on-pr-gated-mainlines) and
> [Repository Merge-Method Settings](#repository-merge-method-settings)
>
> **Scope.** Under [No Bypass](#no-bypass) a direct push to a PR-only branch is
> refused for everyone, so this section applies only to branches without a
> pull-request requirement: spec `latest`, `agents`, `agents-to-dev-*`,
> `live-marketing-website`, `live-docs`, product-named fork branches, and any
> other branch that accepts a direct push. For `dev`, `stable` and `live`, read
> [Landing on PR-Gated Mainlines](#landing-on-pr-gated-mainlines) instead.

When a pull request branch can be merged into its target branch as a
fast-forward, land it by pushing the branch directly at the target:

```bash
git push <remote> <pr-branch>:<target-branch>
```

For example, `git push origin feature/trace-ids:dev`. Prefer this over the
GitHub web UI merge buttons and over `gh pr merge`.

The target branch is one that accepts a direct push: spec `latest`, `agents`,
or a product-named fork branch. PR-gated mainlines (`dev`, `stable`, `live`)
land by a merge commit through the pull request.

### Why

A fast-forward push puts *the reviewed commits themselves* on the mainline: the
same SHAs, the same order, the same trees. None of GitHub's merge buttons do
that.

| Landing method | What ends up on the mainline | Problem |
| -------------- | ---------------------------- | ------- |
| Fast-forward push | The reviewed commits, unchanged | — |
| Create a merge commit | The reviewed commits, plus a new merge commit | The merge commit — and the tree it resolves to — was never reviewed. |
| Squash and merge | One new commit | The reviewed series is collapsed. Individual commits, their messages, and their bisect points are gone. |
| Rebase and merge | Replayed copies of the commits | **Every SHA is rewritten.** What lands is not what was reviewed, and the pull request branch's commits become orphans. |

Two consequences this avoids:

- **SHAs stay meaningful.** A commit SHA quoted in a review, a lock file, a
  workspace manifest pin, a build report, or another repository's commit message
  keeps pointing at the commit that actually landed. After a rebase-merge it
  points at an orphan.
- **The tested artifact is the reviewed artifact.** Re-running a pull request's
  checks on GitHub reuses the pull request's existing merge ref rather than
  recomputing it against the current base, so a pull request whose base moved
  can keep testing a stale tree. Landing by fast-forward takes the merge ref out
  of the picture entirely: what CI ran on the branch tip is exactly what the
  mainline becomes.

### When It Applies

Only when the push is genuinely a fast-forward — the target branch tip must be
an ancestor of the pull request branch tip. Check before pushing:

```bash
git fetch <remote>
git merge-base --is-ancestor <remote>/<target-branch> <pr-branch> && echo fast-forward
```

The command exits 0 when the target is an ancestor, which is exactly the
condition for a fast-forward. `git push` refuses a non-fast-forward update
anyway, but checking first makes the outcome a decision rather than a rejection.

When it is **not** a fast-forward, the target branch has moved since the branch
was cut. Then:

1. Rebase the pull request branch onto the current target branch.
2. Push the rebased branch back to the pull request branch — a force-push to
   *your own* branch.
3. Let the required CI re-run on the rebased tip, and let the reviewer
   re-confirm if the rebase resolved any conflict.
4. Fast-forward once CI is green.

> **Do not force-push a branch you do not own.** If the pull request belongs to
> another contributor, ask them to rebase it. Rewriting someone else's branch to
> manufacture a fast-forward is never an acceptable application of this policy.

This rebase-then-fast-forward recipe is for a *short-lived pull request branch*,
whose commits are not yet anybody's baseline. It is not the recipe for
long-lived branches that have diverged, such as a hotfix on `stable`. Rebasing a
published branch rewrites history other people and other repositories already
reference. For two long-lived branches that both survive, see
[Reconciling Divergent Branches](#reconciling-divergent-branches), which merges
and then fast-forwards both sides. For a stray push to a legacy default branch
(`main` or `master`) that is on its way out, see
[Retiring one](#retiring-one) instead — there the merge goes to the mainline
only and nothing is fast-forwarded.

### What It Preserves

- The reviewed SHAs land unchanged, so review comments, CI runs, and external
  references remain attached to the commits that are now on the mainline.
- No unreviewed merge commit is introduced.
- The pull request branch and the mainline agree — the branch tip *is* the
  mainline tip — so there is no ambiguity about which version landed.
- The mainline history stays linear, which is what repositories that disable
  merge commits are trying to achieve in the first place.

### Interaction With Branch Protection

A fast-forward push is a *direct push to the target branch*. It interacts with
branch protection in two opposite ways, and the difference matters.

- **`required_linear_history` agrees with this policy.** A branch with linear
  history required refuses a merge commit outright, so a fast-forward is the
  only shape of history it will accept.
- **A required pull request is not satisfied by a direct push.** A direct push
  does not satisfy that gate; it would have to go around it, and GitHub permits
  that only for actors on the branch's bypass list. Under
  [No Bypass](#no-bypass) there is no such list: organization and repository
  admins included, nobody can push directly to a PR-only branch.

| Situation | Verdict |
| --------- | ------- |
| Target branch is unprotected, or protected without a pull-request requirement | ✓ Push directly. This is the normal path. |
| Target branch requires a pull request | The push is refused, for everyone (see [No Bypass](#no-bypass)). Land through the pull request, which on a PR-gated mainline means green checks on an up-to-date branch and a merge commit — the only method allowed there (see [Repository Merge-Method Settings](#repository-merge-method-settings)). |

The fast-forward push preserves the reviewed *content*. It does not produce
GitHub's *record* that the review gate was satisfied — that record lives in the
pull request, which is why closing it properly matters (next section). An
admin override used on every merge is not an override, it is an unprotected
branch with extra steps — which is why there is none: `--admin` merges and
admin pushes are refused by design. A branch that needs the fast-forward path
to be routine belongs in a class that accepts direct pushes; it does not get a
bypass, and rebase merging is not a substitute (it rewrites every SHA).

Branch protection and repository rulesets are available on private repositories
under the GitHub **Team** plan, which Metacraft Labs is on. The protection this
section assumes is therefore not limited to the public repositories.

> **Required *approvals* are being removed org-wide; the required *pull request*
> is not.** `infra@live` now declares every `requiredApprovingReviewCount` as `0`
> (2026-09-11) — a review requirement with no available reviewer is a gate nobody
> can open. It deliberately keeps the pull-request requirement itself, because in
> classic branch protection the `required_pull_request_reviews` object *is* the
> "require a pull request before merging" switch. So the rows above that turn on
> "requires a pull request" keep applying; only the approval half is going away.
>
> That declaration is **not yet applied**: as of 2026-09-14 the GitHub API still
> reports `DendrETH@main` at 2 approvals and the `codetracer` ruleset at 1, since
> the governance Terraform plan is import-only while M6 lands. Read the live API,
> not this policy or the Terraform, when deciding whether a specific push will be
> refused.

### Closing the Pull Request

GitHub usually notices that a pull request's head commit has become reachable
from its base branch and marks the pull request **Merged** on its own. That
detection is not guaranteed — it can be missed when the head lives in a fork,
and it is not the same code path as the merge buttons. Check rather than
assume:

```bash
gh pr view <N> --json state,mergedAt,mergeCommit
```

- `state: MERGED` — done. The review record is attached to the landed commits.
- `state: OPEN` while the commits are demonstrably on the target branch — close
  it explicitly, and say where the work landed so the review is not orphaned:

```bash
gh pr comment <N> --body "Landed on \`dev\` as a fast-forward; head \`<sha>\` unchanged."
gh pr close <N>
```

A pull request closed this way reads as **Closed**, not **Merged**. That is a
genuine loss of signal, which is exactly why the comment is not optional: the
landed SHA in the comment is what keeps the review discussion findable from the
commits, and the commits findable from the review. Delete the pull request
branch only after confirming its commits are reachable from the target branch.

### Limits

This does not cover every case, and forcing it where it does not fit is worse
than not using it.

- **Pull requests from forks.** The branch does not exist on the target remote,
  so `git push <remote> <pr-branch>:<target-branch>` has no branch to name. The
  SHAs can still be preserved by pushing the pull request's head ref:

  ```bash
  git fetch <remote> refs/pull/<N>/head
  git push <remote> FETCH_HEAD:<target-branch>
  ```

  but the pull request is less likely to be auto-detected as merged, and the
  contributor's fork branch is no longer a live reference to the landed work.
  For fork contributions, using the repository's allowed merge method is a
  reasonable choice.
- **Merge queues.** A GitHub merge queue owns the target branch tip: it builds
  its own candidate commits and pushes them itself. A direct fast-forward push
  bypasses the queue and can invalidate the candidates it is currently testing.
  Where a branch has a merge queue, the queue wins and this section does not
  apply to that branch. A queue is an opt-in exception since 2026-09-30; see
  [Landing on PR-Gated Mainlines](#landing-on-pr-gated-mainlines).
- **Long-running pull requests.** A branch whose base moves repeatedly needs a
  catch-up round each time. That cost is real, and on a PR-gated mainline with
  a strict up-to-date requirement and many concurrent pull requests it did not
  converge (agent-harbor #605). The `agents` model removes the cause by
  sending `dev` few pull requests. Where this section still applies, it is an
  argument for landing work promptly and keeping branches short-lived, not for
  collapsing the series with a squash.

### Repository Merge-Method Settings

> **Status:** ✓ Decided (coordinator decision 2026-09-30) and enforced by the
> governance renderers in metacraft-labs, agent-harbor and blocksense-network

**A pull request into a PR-gated mainline (`dev`, `stable`, `live`) lands only
as a merge commit.** Squash and rebase merges are forbidden there, in two
places that must agree:

- **The ruleset.** Each PR-gated class in
  [`branch-protection-policy.json`](./branch-protection-policy.json) carries
  `allowedMergeMethods: ["merge"]`, rendered as the `pull_request` rule's
  `allowed_merge_methods`. `gh api repos/<owner>/<repo>/rules/branches/<mainline>`
  reads it back.
- **The repository settings.** Every repository whose mainline is PR-gated has
  `allow_merge_commit = true`, `allow_squash_merge = false`,
  `allow_rebase_merge = false`. The governance renderers derive these from the
  same class field, so a ruleset that allows only merge commits never meets a
  repository that disables them — which would leave **no** allowed method and
  make every pull request unmergeable.

Where a mainline uses a merge queue, its method is `MERGE` for the same
reason. The policy fixes it, and it cannot be overridden per repository. (The
operator withdrew merge queues on 2026-09-30: PR-gated mainlines use strict
required checks, and a queue is only a justified per-repository opt-in; see
[Landing on PR-Gated Mainlines](#landing-on-pr-gated-mainlines).)

**Why.** Of GitHub's merge methods, only the merge commit lands the reviewed
commits unchanged (see [Why](#why) under Landing Changes). Squash collapses
the reviewed series and loses its bisect points; rebase rewrites every SHA, so
review comments, CI runs and SHA pins in `flake.lock` / `repro.lock` point at
orphans. Both break the [`agents` → `dev` → `stable` promotion
workflow](#the-agents--dev--stable-promotion-workflow): after a squash or
rebase the destination holds copies of the source's work under new identities,
the source can no longer be fast-forwarded to it, and merging back re-applies
the same changes. None of this fails at merge time; it surfaces later.

**Consequences for tooling.** `gh pr merge --squash` and `gh pr merge --rebase`
are refused on these branches. Scripts and agents use `gh pr merge --merge`
(or `gh pr merge --auto --merge`), and `gh pr merge --auto` only on a branch
that has opted into a merge queue.

**No linear history on PR-gated mainlines.** `required_linear_history`
forbids merge commits. On a branch where merge commits are the only allowed
method, it would make the branch unmergeable. The policy states it explicitly
(`requiredLinearHistory: false` on `stable`, `dev` and `live`), and the
governance renderers refuse the combination, whether it comes from a ruleset
or a classic branch protection. The Layer-0 bootstrap's classic protection of
infra `live` no longer sets it either.

**Not in scope.** Branches that accept direct pushes (spec `latest`, `agents`,
`agents-to-dev-*`, product-named fork branches) carry no `pull_request` rule
and are landed by a fast-forward push. Repository settings of repositories without a PR-gated
mainline are left as they are.

Settings before the change, read from the GitHub API on 2026-09-14 and
2026-09-29, for the record:

| Repository | Merge commit | Squash | Rebase |
| ---------- | ------------ | ------ | ------ |
| `devops-modules`, `codetracer`, agent-harbor `agent-harbor`, blocksense `infra` | ✗ | ✗ | ✓ |
| `infra` | ✗ | ✓ | ✓ |
| `runquota`, `reprobuild`, most others | ✓ | ✓ | ✓ |

## Agent Task Continuity

When an agent is already working through an approved implementation, CI-fix, or
branch-stabilization task, it should keep iterating on the active work until the
task is complete or concretely blocked. Status updates should be concise and
incidental to the work; agents should not stop only to report progress unless
the user explicitly asks for a status-only update, pause, or handoff.

## Concurrent Agent Flow

1. Start or refresh `agents` from `dev`.
2. Agents push and pull `agents` frequently while working through overlapping
   changes. Feature branches land on `agents`, not through pull requests into
   `dev`.
3. Resolve conflicts on `agents` instead of allowing private branches to drift
   for long periods.
4. Run the repository's pre-commit checks locally before every push. On
   `agents` they are the only gate: no CI runs there. See
   [`agents` Has No CI: Local Gates Only](#agents-has-no-ci-local-gates-only).
   Never push with `--no-verify`; after a `repro` upgrade, re-anchor the
   managed hooks with `repro hooks ensure --vcs <worktree>`.
5. Promote as a stabilization event: find or create the open
   `agents-to-dev-<YYYY-MM-DD>` branch, stabilise it locally until the full
   test suite passes, then open its single pull request into `dev`, which runs
   the required CI. See
   [How To Promote `agents` to `dev`](./how-to-promote-agents-to-dev.md).

## Specification Repository Branches

Specification repositories use a single branch named `latest`.

- `latest` is the GitHub default branch for specification repositories.
- `latest` contains the current version of all specs, policies, and design
  documents.
- Updates should be pushed to `latest` as soon as they are made.
- Contributors and agents should synchronize eagerly: pull before starting work,
  push completed updates promptly, and pull again before continuing after another
  contributor has updated the branch.
- When a spec update is made while handling a larger task, agents should push
  the spec update immediately and then resume the larger task without stopping
  for a status-only report unless the user explicitly asks for one.
- Long-lived feature, release, staging, and development branches are not part of
  the normal spec-repo workflow.
- Short-lived local or pull-request branches may be used for review mechanics, but
  they should land on `latest` quickly and should not become separate lines of
  specification history. Land them by fast-forward push
  (`git push <remote> <pr-branch>:latest`); see
  [Landing Changes](#landing-changes-prefer-a-fast-forward-push).
- CI and documentation checks for spec repositories must run on `latest`.
- `latest` is **not PR-only**: pushing to it directly is allowed and is the
  normal way to land a spec update. Its protection blocks only deletion and
  force-push (`requirePullRequest: false` in
  [`branch-protection-policy.json`](./branch-protection-policy.json)). A pull
  request stays available for changes that want review, but it is not required.
  Product `dev` and infra `live` remain PR-only.

Specification repositories must not adopt the product repository branch model
unless they become product repositories.

## Infrastructure Repository Branches

Infrastructure repositories use a single branch named `live`.

- `live` is the GitHub default branch for infrastructure repositories.
- `live` represents the current desired operational state and the normal source
  of truth for applied infrastructure.
- Infra repositories should not use long-lived `dev`, `stable`, `staging`, or
  release branches.
- Short-lived local or pull-request branches may be used for review, plan output,
  static checks, and staged approval, but they should land on `live` promptly,
  by a merge commit once their checks are green on an up-to-date branch; see
  [Landing on PR-Gated Mainlines](#landing-on-pr-gated-mainlines). Before
  merging, confirm that the plan comment CI posted is newer than the head
  commit: plan comments are edited in place, so a stale one can describe a
  previous head.
- Environment differences should be represented as directories, modules, hosts,
  variables, deployment targets, or other explicit configuration inside the repo,
  not as long-lived environment branches.
- Apply and deployment workflows should run from `live`. Any emergency workflow
  that applies from another ref must be explicitly documented in `AGENTS.md`.
- CI for pull requests should produce the relevant plans, diffs, formatting
  checks, and static validation, but it should not silently apply infrastructure.

Infrastructure repositories must not adopt the product repository branch model
unless they become product repositories.

## Product-Adapted Third-Party Forks

When Metacraft forks a third-party repository to adapt it for a particular
product, the canonical adaptation branch is named after that product.

Examples:

| Product | Adaptation branch |
| ------- | ----------------- |
| CodeTracer | `codetracer` |
| IsoNim | `isonim` |
| Vivafolio | `vivafolio` |

Rules:

- Product adaptation branches must use lowercase, hyphen-separated product names.
- A fork dedicated to one Metacraft product should use the product branch as its
  GitHub default branch.
- A fork adapted for multiple products may carry one branch per product.
- Upstream-tracking branches may exist to mirror the third-party project, but
  product-specific Metacraft changes must live on the product-named branch.
- Product-named fork branches are normally rebased on top of the relevant
  upstream branch so the Metacraft adaptation remains a clear patch stack. This
  keeps adaptation pull requests fast-forwardable, which is the preferred way to
  land them — see [Landing Changes](#landing-changes-prefer-a-fast-forward-push).
- Merge commits are allowed only when Metacraft does not intend to merge the work
  upstream and the repository explicitly documents that exception in `AGENTS.md`.
- CI workflows, manifests, and dependency pins must reference the product-named
  branch when consuming the adapted fork.
- Product-named fork branches do not imply the product repository `stable` / `dev`
  / `staging` model. Use the product repository model only if the fork becomes a
  first-class product repository.

<a id="nixpkgs-forks-upstream-channel-metacraft-branches-2026-10-02"></a>

### nixpkgs Forks: `<upstream-channel>-<org>` Branches (2026-10-02)

> **Status:** Owner direction of 2026-10-02. The force-update exception and the
> decisions below were **confirmed by the owner on 2026-10-03**. On 2026-10-10
> the owner extended this subsection to `agent-harbor/nixpkgs`, with the suffix
> naming the organization that owns the fork. Both forks are being migrated;
> see
> [Where `metacraft-labs/nixpkgs` stands](#where-metacraft-labsnixpkgs-stands)
> and
> [Where `agent-harbor/nixpkgs` stands](#where-agent-harbornixpkgs-stands).

The source of this subsection is the owner's direction, verbatim:

> For nixpkgs forks, the policy should be that we maintain branches that mirror
> the release upstream channel, but have a -metacraft suffix. All of our packages
> are to be rebased on top of these branches, always ready for upstream
> submissions and eventual merging in the official nixpkgs.

and, on 2026-10-10, about `agent-harbor/nixpkgs`, verbatim:

> should stay related to agent-harbor products, but the same release principles
> apply to it as well.

A nixpkgs fork carries packages for several products on several upstream
channels, so the single product-named adaptation branch described above does not
fit it. Each GitHub organization keeps at most one nixpkgs fork, which carries
that organization's products only. The forks today:

| Fork | Suffix (`<org>`) | Carries |
| ---- | ---------------- | ------- |
| `metacraft-labs/nixpkgs` | `-metacraft` | Metacraft Labs products (reprobuild, codetracer, gosti, io-mon, runquota) |
| `agent-harbor/nixpkgs` | `-agent-harbor` | Agent Harbor products: the `agent-harbor` package, its NixOS module and its NixOS test |

For every nixpkgs fork:

- **Naming.** Each maintained branch is named `<upstream-channel>-<org>`, after
  the upstream release channel it mirrors, where `<org>` names the organization
  that owns the fork: for example `nixos-unstable-metacraft`,
  `nixpkgs-unstable-metacraft`, `nixos-26.05-metacraft` and
  `nixpkgs-26.05-darwin-metacraft` in `metacraft-labs/nixpkgs`, and
  `nixos-26.05-agent-harbor` in `agent-harbor/nixpkgs`. The suffix says whose
  packages a branch carries, so a consumer that uses both forks can tell their
  branches apart.
- **Each branch tracks its upstream channel.** `nixos-26.05-metacraft` is
  upstream `nixos-26.05` with our packages on top.
- **Our packages are commits rebased on top of the channel**, never merges. They
  are kept upstream-submittable at all times, so each one is ready for submission
  to official nixpkgs and for eventual merging there.
- **Rebasing is the update flow.** A branch is brought up to date by rebasing our
  commits onto the current head of its upstream channel.

**Force-update exception (confirmed by the owner, 2026-10-03).** A rebase
rewrites the branch, so publishing it is a force-update. That is an exception to
"Never force-push a shared branch" ([Agent Landing Branch](#agent-landing-branch))
and to [Reconciling Divergent Branches](#reconciling-divergent-branches), and it
is scoped narrowly:

- it applies only to the `<upstream-channel>-<org>` branches of a nixpkgs
  fork;
- it covers only the rebase of our commits onto the branch's upstream channel,
  which is the update flow above;
- the update is made by the fork's sync automation, with a lease on the tip the
  run started from. Nobody force-pushes these branches by hand;
- every other branch of the fork, and every branch of every other repository,
  stays under the general rule.

**Enforcement.** A repository ruleset on each fork covers `*-<org>`: it
refuses creation, update, force-update and deletion to everyone except the
repository's deploy keys. Each fork has exactly one write deploy key, the sync's
(secret `CHANNEL_PUSH_KEY`); GitHub's `DeployKey` bypass covers every deploy key
of a repository, so adding another write deploy key widens the exception and is
not allowed. This bypass is the documented exception to [No Bypass](#no-bypass):
one repository per organization, one reason, recorded with the ruleset in the
organization's governance root: `metacraft-labs/infra` (`governance.nix` and
`no-bypass-policy.nix`, ruleset `metacraft-channel-branches`) and
`agent-harbor/infra` (`governance.nix` and the `noBypassPolicy` of `root.nix`,
ruleset `agent-harbor-channel-branches`).

**Decisions (owner, 2026-10-03).** For `metacraft-labs/nixpkgs`:

1. **Default branch.** It stays `metacraft-ci`, which holds only the README and
   the automation. It tracks no upstream channel, so the suffix rule does not
   apply to it. (GitHub runs scheduled workflows only from the default branch.)
2. **Where our commits are authored.** On `metacraft`: one series, upstream
   `nixos-unstable` plus our package commits, touching only `pkgs/by-name/`. The
   sync rebases that one series onto every channel, so every `-metacraft` branch
   carries the same commits and they cannot drift apart. Contributors work on
   `metacraft`; nobody commits to a `-metacraft` branch.
3. **How consumers pin.** Consumers follow a `-metacraft` branch and let
   `flake.lock` (a `github:` input) or `nix-channel` fix the revision. Consume a
   `-metacraft` branch; never branch from it, since it is rewritten on every
   sync. Every published revision stays fetchable under
   `refs/archive/<branch>/<UTC timestamp>`, pushed atomically with the branch.
   These refs are not branches or tags, and are never deleted.
4. **Transition.** Until **2026-10-17** the sync publishes each revision under
   both names, `<channel>-metacraft` and the old unsuffixed `<channel>`, in one
   atomic push, and archives it under both. The cut-over is a flag in
   `channels.json` on `metacraft-ci` (`legacyBranches.publish`). After the
   cut-over, the unsuffixed branches are tagged at their final tips and frozen,
   not deleted: a released installer or a user's configuration may still name
   them.
5. **Retired branches.** A retired branch keeps its last tip as the tag
   `archive/branch/<name>`. `master` (a stale mirror of upstream) is deleted
   without a tag; `metacraft-labs-packages-2026-06-04` and `reprobuild-m4` are
   tagged, then deleted.

#### Where `metacraft-labs/nixpkgs` stands

As of 2026-10-04:

- **Published.** The four `-metacraft` branches were created at the verified tips
  of their unsuffixed twins, then published by the updated sync (automation
  `metacraft-ci` `be42142`, run
  [37134019252](https://github.com/metacraft-labs/nixpkgs/actions/runs/37134019252)):
  build, smoke test, publish under both names with `refs/archive/` entries for
  both, and install-and-verify from the `-metacraft` branch on x86_64-linux and
  aarch64-darwin all passed.
- **Retired.** `master` (`15869aa3b532`) was deleted;
  `metacraft-labs-packages-2026-06-04` (`06a4933d0d18`) and `reprobuild-m4`
  (`bc755f3034ad`) were tagged `archive/branch/<name>` and deleted.
- **Consumers.** The fork's README and `metacraft-pm`'s distribution documents
  use the new names. reprobuild's installer, its tests and docs use them on
  `agents` (`ff2e68d9c`), which has not reached `dev` yet. Released installers
  that still name the unsuffixed branches resolve to their frozen tips (see
  "Frozen" below) and stop receiving updates.
- **Enforced.** Since 2026-10-04 (`infra` #1701, `508b90da1`, apply run
  [37179283045](https://github.com/metacraft-labs/infra/actions/runs/37179283045))
  the ruleset described under "Enforcement" is active on the fork as
  `metacraft-channel-branches`. It covers `refs/heads/*-metacraft` and refuses
  creation, update, force-update and deletion. Its one bypass actor is
  `DeployKey`, mode `always`. The fork's only write deploy key is the sync's
  (`CHANNEL_PUSH_KEY`), and the exception is recorded in `infra`'s
  `no-bypass-policy.nix`. Sync run
  [37181839977](https://github.com/metacraft-labs/nixpkgs/actions/runs/37181839977)
  then published through it: GitHub reported "Bypassed rule violations" for
  each force-updated `-metacraft` branch. All four branches were published,
  archived under `refs/archive/` and verified. The fork is also classified as a
  nixpkgs fork in `forbidden-branches-config.nix`, with `metacraft-ci` as its
  adaptation branch, so its `forbidden-branches` ruleset refuses `agents` and
  `agents-to-dev-*`.

- **Frozen.** On 2026-10-20 legacy publishing was turned off on
  `metacraft-ci` (`faf40d2`, `"legacyBranches": { "publish": false, … }`), so
  only the `-metacraft` branches move. Each unsuffixed branch stays at its final
  tip, tagged `archive/branch/<name>`: `nixos-unstable` `5bd1fecc1df5`,
  `nixpkgs-unstable` `b95be3b19481`, `nixos-26.05` `9e653044fec7`,
  `nixpkgs-26.05-darwin` `6a7bac9af83a`, each equal to its `-metacraft` twin at
  the time. The branches are not deleted, because lock files and channels may
  still name them. The fork's README records the same table (`7917078`), and
  the reminder issue (metacraft-labs/nixpkgs#5) is closed.

#### Where `agent-harbor/nixpkgs` stands

**Decisions (owner, 2026-10-10).** This subsection covers `agent-harbor/nixpkgs`.
It carries Agent Harbor products only, and follows decisions 1 to 4 for
`metacraft-labs/nixpkgs` above in the same form. The owner decided the scope,
the `-agent-harbor` suffix, an automation-only default branch, the ruleset
through `agent-harbor/infra` and a transition window for the old names. On
2026-10-13 the owner decided that the authoring branch `agent-harbor` is
rewritten to the cleaned series (its old tip archived), that NixOS 25.05 keeps
a channel branch, and that only `agent-harbor-25.11` is frozen. The concrete
names and dates below are the migration plan's:

1. **Default branch.** `agent-harbor-ci`, which holds only the README and the
   automation (the sync is adapted from `metacraft-labs/nixpkgs`'s
   `metacraft-ci`).
2. **Where our commits are authored.** On `agent-harbor`: upstream
   `nixos-unstable` plus one series; package updates are committed on top of
   it and the sync fans them out. Because the fork carries a NixOS module
   and its test as well as a package, the series may touch `pkgs/by-name/`,
   `nixos/modules/` and `nixos/tests/` (the `seriesPaths` of the fork's
   `channels.json`), and the sync runs the module's NixOS test before it
   publishes a `nixos-*` channel.
3. **Channel branches.** `nixos-unstable-agent-harbor`,
   `nixpkgs-unstable-agent-harbor`, `nixos-26.05-agent-harbor`,
   `nixpkgs-26.05-darwin-agent-harbor` and `nixos-25.05-agent-harbor`, guarded
   by the ruleset `agent-harbor-channel-branches` from `agent-harbor/infra`.
   `nixos-25.05-agent-harbor` tracks a release upstream no longer supports; it
   is kept for a NixOS host deliberately pinned to 25.05, which still needs our
   package updates. Where a rebase onto a channel merges cleanly but changes
   more than the series does (25.05 today), the sync refuses it unless the
   channel lists a fixup patch in `channels.json` that restores exactly the
   series' change.
4. **Transition.** The fork used to keep one hand-maintained branch per NixOS
   release, named with a prefix (`agent-harbor-25.05`, `agent-harbor-25.11`,
   `agent-harbor-26.05`). `agent-harbor-26.05` and `agent-harbor-25.05` are
   published alongside `nixos-26.05-agent-harbor` and
   `nixos-25.05-agent-harbor` for two weeks after the channel branches are
   first published (the date is `legacyBranches.until` in `channels.json`),
   then tagged `archive/branch/<name>` and frozen, not deleted.
5. **Retired branches.** `agent-harbor-25.11` tracks a NixOS release upstream
   no longer supports and nothing uses: it is tagged
   `archive/branch/agent-harbor-25.11` and frozen, not deleted, because a
   configuration may still pin it. The pre-migration tips of `agent-harbor`,
   `agent-harbor-26.05` and `agent-harbor-25.05` stay fetchable under
   `refs/archive/<branch>/`.

**Status (2026-10-13).** Migrated. `agent-harbor` was rewritten to the clean
series and the pre-migration tips archived under
`refs/archive/<branch>/20261013T095236Z`; `agent-harbor-25.11` is tagged
`archive/branch/agent-harbor-25.11`. `agent-harbor/infra` #515 made
`agent-harbor-ci` the default branch and applied the ruleset
`agent-harbor-channel-branches`. The sync's runs 38384670080 and 38386090018
first published all five channel branches, with `agent-harbor-26.05` and
`agent-harbor-25.05` published alongside until 2026-10-28.

**Frozen (2026-10-29).** Legacy publishing was turned off on `agent-harbor-ci`
(`490977d`), so only the `-agent-harbor` branches move. `agent-harbor-26.05`
(`18c2fa4c6d38`) and `agent-harbor-25.05` (`0e8079b46773`) stay at their final
tips, tagged `archive/branch/<name>`, each equal to its `-agent-harbor` twin at
the time. They are not deleted, because lock files may still name them. The
fork's README records the same table (`978e2e4`).

## Branch Protection and CI

| Branch pattern | Applies to | Protection | CI expectation |
| -------------- | ---------- | ---------- | -------------- |
| `stable` | Product repos | Protected default branch; no force pushes; PR-only; merge commits only. | Release, package, and compatibility checks pass on an up-to-date branch (strict). |
| `dev` | Product repos | Protected integration branch; no force pushes; PR-only; merge commits only. | Full required CI passes on an up-to-date branch (strict) before every merge. |
| `staging`, `staging-*` | Product repos | Protected deployment branches; deployment permissions controlled by repo owners. | Build, smoke, and deployment workflows run through CI. |
| `agents` | Product repos | Shared integration branch; direct pushes may be allowed for approved participants; avoid force pushes unless explicitly coordinated. | **No CI** (*2026-09-29*). Local pre-commit checks, enforced at push time by reprobuild's pre-receive gate; the full gate runs when `agents` is promoted to `dev`. |
| `agents-to-dev-*` | Product repos | Short-lived stabilisation branch; unprotected beyond the baseline: direct push, no required pull request, deletion allowed (it is deleted after landing); never force-pushed or rebased. | **No CI on push.** CI runs only on its pull request into `dev`. |
| `latest` | Spec repos | Protected default branch; **direct pushes accepted** (no pull request required); no deletion; no force pushes unless explicitly coordinated. | Markdown, link, spelling, and spec validation checks pass. |
| `live` | Infra repos | Protected default branch; no force pushes; PR-only; merge commits only; apply permissions controlled by repo owners. | Formatting, static validation, plan, and diff checks pass on an up-to-date branch (strict); deployment workflows run from `live`. |
| `<product>` | Product-adapted third-party forks | Protected adaptation branch; force pushes only for coordinated rebases. | Build and compatibility checks relevant to the consuming product pass. |

CI workflow branch filters must include the branch names they protect or deploy.
Do not leave workflows listening to a legacy default branch (`main` or `master`)
after a repository has migrated to this policy — neither as the only trigger nor
as a second trigger alongside the mainline. Such a trigger is also a reference
that blocks the branch's deletion.

**Machine-readable form.** The table above is also maintained as
[`branch-protection-policy.json`](./branch-protection-policy.json) — the shared
data consumed by each organization's Terraform governance configuration to
render GitHub branch protection / repository rulesets. Keep the two in sync;
this prose is authoritative for intent. Each mainline class states explicitly
whether it is PR-only (`requirePullRequest`: `true` for `stable`, `dev`, and
`live`; `false` for `latest`), separately from `requirePullRequestReview`, which
governs only the required approval count. Each PR-gated class carries
`strictRequiredStatusChecks: true`, and a `mergeQueue` object that is
**disabled** (`enabled: false`): the settings a repository gets if it opts into
a queue, with a documented reason. The JSON fixes only *which branch
classes gate on CI* (via category `statusCheckKinds`), not the concrete check
names, so a single shared policy stays organization- and repository-agnostic.

Each PR-gated class also carries `allowedMergeMethods` (`["merge"]`), the
pull-request rule's allowed merge methods. The renderers derive the covered
repositories' merge-method settings (`allow_merge_commit` /
`allow_squash_merge` / `allow_rebase_merge`) from it — see
[Repository Merge-Method Settings](#repository-merge-method-settings).

### No Bypass

Branch protection binds **everyone**, administrators included. No ruleset
carries a bypass actor, every ruleset is `active` (not `evaluate`), and every
classic branch protection sets `enforce_admins` and names no pull-request
bypassers. This holds in every organization that renders the shared policy
(metacraft-labs, agent-harbor, blocksense-network). The machine-readable form
is `noBypass` in `branch-protection-policy.json`.

**Why.** Agents act under their operator's identity: they hold the operator's
GitHub credentials and push as the operator. A bypass the operator holds, such
as `OrganizationAdmin`, a repository role, `enforce_admins = false` or
`pull_request_bypassers`, is therefore a bypass every agent holds. A PR-only
mainline with an admin bypass is PR-only for everyone except the actors most
likely to push to it directly by mistake. (Operator decision 2026-09-25. It
supersedes the earlier Phase P model of "protect the mainline, but keep the
org-admin escape hatch", and the evaluate→active rollout schedule.)

**Consequences.**

- `gh pr merge --admin` and direct pushes to a PR-only branch are refused for
  everyone. A mainline that tooling must write directly belongs in a class
  (or a per-repository override) that is not PR-only, like spec `latest`. It
  does not get a bypass.
- Automation that writes to a PR-only branch opens a pull request, or targets
  `agents`.
- An exception is **explicit, narrow and documented**: one resource, one
  reason, recorded in the organization's governance root, where the renderer
  refuses an undocumented one. An exception names a specific actor, such as
  a release GitHub App by its `Integration` id, never an admin role. It is an
  operator decision, not something an agent grants itself.
- Emergency recovery goes through a reviewed governance change, which the
  Terraform pipeline applies, not through a standing bypass.

### Landing on PR-Gated Mainlines

<a id="merge-queue-on-pr-gated-mainlines"></a>

> **Status:** ✓ Policy (operator decision 2026-09-30): strict required checks
> plus merge-commit-only; a merge queue is an opt-in exception |
> ❌ The org-wide merge-queue requirement of 2026-09-29 is withdrawn
> (Sovereign-CI-Fleet P5 superseded) | 🚧 agent-harbor `dev`'s queue is being
> removed

**A pull request into a PR-gated mainline (`dev`, `stable`, `live`) lands when
its required checks are green on a branch that is up to date with the
mainline, and it lands as a merge commit.**

- **Strict up-to-date required checks.** The branch must contain the current
  mainline tip before it can merge. Catch up by **merging** the mainline into
  the pull request branch (`git merge origin/<mainline>`, or
  `gh pr update-branch <N>`), never by rebasing it.
- **Merge commit only** (see
  [Repository Merge-Method Settings](#repository-merge-method-settings)):
  `gh pr merge <N> --merge`, or `gh pr merge <N> --auto --merge` to arm it.
- **One CI run per landing.** The `pull_request` checks run on the merge of the
  current mainline with the pull request. Because the branch is up to date,
  the landed merge commit has exactly that tree. What landed is what was
  tested, without a second run.

**Why not a merge queue.** On 2026-09-29 every PR-gated mainline was to get a
GitHub merge queue, to break the rebase loop that strict checks produce when
many pull requests compete for a mainline with long CI (agent-harbor #605 was
rebased five times without merging). The `agents` model removes that
condition instead: feature work lands on `agents`, and `dev` receives about one
pull request per promotion (an `agents-to-dev-<date>` branch; see
[How To Promote `agents` to `dev`](./how-to-promote-agents-to-dev.md)), plus
the rare hotfix. With so few pull requests, a queue has nothing to batch or
serialise, and it **doubles** CI: every landing runs the checks once on the
`pull_request` event and again on the `merge_group` candidate. On a fleet
where Windows has two runner slots, that second run is the cost that matters.

**A merge queue remains an option** for a repository with genuinely many
independent pull requests into its mainline. It is a per-repository exception:
the repository's governance configuration names it, with the reason (the
measured pull-request rate and CI duration that make the rebase loop real).
Where a repository opts in:

- the queue uses the settings in
  [`branch-protection-policy.json`](./branch-protection-policy.json)
  (`branchClasses.<class>.mergeQueue`, disabled by default), with method
  `MERGE`;
- every workflow that produces a required check triggers on `merge_group`
  **before** the queue is enabled, with identical check names (see
  [CI Workflow Standards § Merge queue triggers](./ci-workflow-standards.md#merge-queue-triggers-merge_group)).
  A required check that never reports on `merge_group` freezes the mainline
  silently: queued pull requests wait until the check timeout and are dropped;
- the strict up-to-date requirement is turned off on that branch, since the
  queue gives the same guarantee;
- pull requests land with `gh pr merge <N> --auto`, and never by a direct push,
  which would invalidate the candidates the queue is testing.

| Branch class | PR-gated? | Landing |
| ------------ | --------- | ------- |
| Product `dev` | Yes | Strict required checks, merge commit. Receives promotion and hotfix pull requests only. |
| Product `stable` | Yes | Strict required checks, merge commit. Promotions from `dev` are rare. |
| Infra `live` | Yes | Strict required checks, merge commit. In a Terraform repository, first confirm the plan comment is newer than the head commit (it is edited in place). |
| Spec `latest` | No — direct push | Fast-forward push. |
| Product `agents`, `agents-to-dev-*` | No — direct push | Push; no CI (next section). |
| Product `staging`, `staging-*` | No — owner-controlled promotion | Not a pull-request target. |
| Product-adapted fork branch | No | Fast-forward of a rebased patch stack. |

**Required checks must be declared to gate anything.** Most metacraft-labs
`mainline-protect` rulesets carry no `required_status_checks` today (the
governance engine left concrete check names to a later per-repository layer).
Until a repository declares its required checks, "green checks" is a
discipline of the person landing, not a rule GitHub enforces. Declaring them,
with the strict setting, is part of each repository's adoption.

**Future lever: test certificates.** Once CI consumes reprobuild test
certificates (Sovereign-CI-Fleet P3, building on P6), the promotion pull
request's CI verifies the certificates the stabilising agent obtained locally,
per platform, instead of re-running the suite. See
[`agents` Has No CI: Local Gates Only](#agents-has-no-ci-local-gates-only).

### `agents` Has No CI: Local Gates Only

> **Status:** ✓ Policy (operator decision 2026-09-29): no CI workflow runs on
> `agents` | ⚠ Enforcement is partial. The local pre-commit checks exist,
> but reprobuild does not yet enforce them at push/receive time (gaps below)

**No CI job runs on the `agents` branch.** No workflow triggers on a push to
`agents` and no workflow runs on a pull request whose base is `agents`. This
supersedes the earlier two-tier model, which ran a minimal
"lightweight" CI (the repository's pre-commit / prek suite) on every
`agents` push. That tier still put too much load on the runners for little
benefit: it ran checks that the pushing agent is required to have run already,
on the shared fleet, once per push.

**Quality gates on `agents` are local.** They are the repository's pre-commit
checks: formatting, linting and hygiene. The agent or developer runs them on
the machine where it works, before it pushes. This is where the gate belongs:

- it costs resources only on the machine that made the change, not on the
  shared runner fleet;
- the agent is required to satisfy the pre-commit rules anyway, so a CI rerun
  only confirmed what should already be true;
- a failure is reported before the change reaches the shared branch, not after
  it.

**Target state: enforced at push/receive time by reprobuild.** A local check
can be skipped (`git commit --no-verify`, hooks never installed, an agent that
never entered the dev shell). The enforcement point that `--no-verify` cannot
reach is reprobuild's **push gateway**: a bare repository that the checkout
pushes to, whose `pre-receive` hook verifies signed **test certificates** before
forwarding the push to GitHub. The target is that a push to `agents` is
accepted only when it carries a certificate that the repository's pre-commit
check set passed on the pushed commit. It is the same mechanism that gates
required tests, applied to the pre-commit checks. Specifications in
reprobuild-specs:

- [Test-Certificates.md](../../reprobuild-specs/Test-Certificates.md):
  daemon-signed certificates, `repro certify`, and receiving-side enforcement.
- [CLI/gateway.md](../../reprobuild-specs/CLI/gateway.md): `repro gateway
  pre-receive` / `post-receive`.
- [Push-Gateway-Wiring-And-Policy.md](../../reprobuild-specs/Push-Gateway-Wiring-And-Policy.md):
  how a gateway is attached to a checkout, and where its policy comes from.
- [Pre-Commit-Check-Sets.md](../../reprobuild-specs/Pre-Commit-Check-Sets.md):
  the declarative, shared pre-commit check set and its refusing arm. §9
  explains why "mandatory" needs the server-side tier.

Implementation state, 2026-09-29:

| Piece | Status | Notes |
| ----- | ------ | ----- |
| Managed `pre-commit` hook (`repro hooks ensure --vcs`), coexisting with the `pre-commit` framework / prek | ✓ | Runs, but deliberately **never refuses** a commit today. |
| Pre-push publication check (`repro check --mode=pre-push`) | ✓ | Advisory: `git push --no-verify` bypasses it. |
| Test certificates: issuance, daemon signing, key registration, transport, policy | ✓ | Test-Certificates milestones TC-1 … TC-7 done. |
| Gateway `pre-receive` / `post-receive` serving path | ✓ | Verifies certificate coverage and rejects an uncovered push, even with `--no-verify`. |
| **Attaching a gateway to a real checkout** | ☐ | Push-Gateway-Wiring PG-0, PG-2 … PG-13 planned: nothing routes a push through a gateway today. |
| **Pre-commit check set as a declared, refusing check** (`repro check --mode=pre-commit`) | ☐ | Pre-Commit-Check-Sets PCS-0 … PCS-8, all planned. |
| **Pre-commit checks covered at `pre-receive`**, as a certified target or a content rule | ☐ | Handed off by PCS-6. The tree-input contract for `pre-receive` rules is deferred in User-Contributed-Hook-Rules.md §13. |

Until those gaps close, the gate on `agents` is the agent's own discipline, and
the full CI that runs on the promotion pull request into `dev`.
A red `agents` is tolerated, as before. It blocks only promotion.

**Consequences.**

- Remove any workflow, or any `branches:` entry, that triggers CI on `agents`.
  The P2 "lightweight CI on `agents`" workflows are withdrawn, not merely left
  unrequired. See
  [CI Workflow Standards § No CI on `agents`](./ci-workflow-standards.md#no-ci-on-agents).
- Before every push to `agents`, run the repository's pre-commit checks
  (`prek run --all-files`, or the repository's `just` target), and do not push
  with `--no-verify`. If the managed hooks fail after a `repro` upgrade,
  re-anchor them with `repro hooks ensure --vcs <worktree>`; do not skip them.
- The same applies to the `agents-to-dev-*` stabilisation branches: no
  workflow triggers on a push to them.
- The mainline gate is unchanged. The promotion pull request (from an
  `agents-to-dev-<date>` branch into `dev`) is a stabilization event, and it
  runs the full required CI on an up-to-date branch.
- Reprobuild build/test certificates that let the mainline gate trust work
  already proven locally (the promotion pull request's CI verifying
  certificates instead of re-running the suite, Sovereign-CI-Fleet P3), and
  per-repository auto-merge fleets, are later additions that build on this
  model.

### Test Scope: Focused on `agents`, Complete at Promotion

> **Status:** ✓ Policy (operator decision 2026-10-16)

**Complete test-suite runs belong to promotion.** The stabilisation branch
(`agents-to-dev-<YYYY-MM-DD>`) runs every suite the repository has, on every
platform the agent can reach, and the failures found there are fixed forward
on that branch. See
[The `agents` → `dev` → `stable` Promotion Workflow](#the-agents--dev--stable-promotion-workflow).

**During development, the agent chooses which tests to run.** This covers
feature milestones, issue fixes and the reviews of both. The selection is:

- the tests the change adds, and the tests a milestone names as required;
- the tests that exercise the code the change touches, such as the package
  tests of each changed crate or module and the integration or end-to-end
  targets that drive the changed paths.

A reviewer checks that this selection fits the change and that it passes. It
does not rerun the complete suite, and it does not build an unchanged tree to
get a baseline.

**Where the repository runs its tests through `repro test` or `ct test`, the
baseline is already recorded.** Both runners write every test execution to the
shared RunQuota store (`ext_test_execution`, see reprobuild `docs/stats.md`),
and `repro_test_runner stats` answers from it:

```sh
repro_test_runner stats new-failures --json      # new vs long-standing, per host and pooled
repro_test_runner stats last-pass "suite::case"  # last passing run: when, at which revision, on which host
repro_test_runner stats flaky --json             # tests that both passed and failed in the window
```

A failure the store reports as long-standing or flaky was red before the
change. A new failure in the code the change touches is the change's to fix.
Read the per-host columns as well as the pooled one: a test that fails on only
one host is a host problem, not a regression.

**A failure outside the change's area does not block landing on `agents`.** A
red `agents` is tolerated and blocks only promotion. If you notice such a
failure and it is not recorded yet, record it as
[recording-issues.md](./recording-issues.md) describes, instead of fixing it
inside an unrelated change.

**Repositories differ, so each `AGENTS.md` states its own scope.** A repository
whose complete suite runs in minutes can ask for it before every push. One
whose suite takes hours says so and names the focused targets to use instead
(see [repo-requirements.md § Concise `AGENTS.md`](./repo-requirements.md)).
Where a repository's `AGENTS.md` says nothing, use the focused selection above.

### The `agents` → `dev` → `stable` Promotion Workflow

> **Status:** ✓ Dated stabilisation branch `agents-to-dev-<YYYY-MM-DD>`
> (operator direction 2026-09-30); it replaces both the "stabilize on
> `agents`" default and the `merge-agents-to-dev-${DATE}` branch name of the
> earlier two-strategy model

The sections above say *where* checks run (locally on `agents` and on the
stabilisation branch; full CI on the promotion pull request into the
mainline); this section says *how* work flows from `agents` up to the mainline
and how divergence is reconciled. It is written for product repositories
(`agents` → `dev` → `stable`); infra and spec repositories have no `agents`
tier today and promote directly to `live` / `latest`. The step-by-step
procedure, with commands, is
[How To Promote `agents` to `dev`](./how-to-promote-agents-to-dev.md).

**Creating `agents`.** When a repository has no `agents` branch yet, create it
from the **tip of `dev`**. Agents always integrate on top of the current stable,
gated base.

**Where new work starts.** A new coding task normally branches from **`dev`** —
the gated, stable base — and is merged into `agents`. Start from `agents` only
when the task genuinely depends on work that exists **only** in `agents` and has
not yet been promoted to `dev`.

**Promoting `agents` → `dev`: through a dated stabilisation branch.** The aim
is the least CI: agents debug and verify locally, and CI runs once, on the
single promotion pull request.

1. **Find or create the branch, first.** The branch is named
   `agents-to-dev-<YYYY-MM-DD>`, the date of its creation in UTC. An agent
   tasked with promoting `agents` first looks for one that is not yet landed
   (its tip is not an ancestor of `dev`, or its pull request into `dev` is
   open). If one exists, the agent contributes to it; there is never a second
   one in parallel. If none exists, the agent creates it **immediately** from
   the current `agents` tip and pushes it, before any other work, so that
   concurrent agents converge on it.
2. **Stabilise on it.** The branch is cut from `agents` **once**. Stabilisation
   is fix commits made directly on it, verified locally: pre-commit checks and
   the full test suites, on every platform the agent can reach, with test
   certificates where the repository supports them. Pushes to it run no CI.
   **Merging `agents` into it again is rare**: only when an important fix has
   landed on `agents` that the stabilisation needs. It effectively restarts the
   stabilisation, because every other unverified commit on `agents` comes in
   with it. The branch is never rebased or force-pushed.
3. **Open one pull request into `dev`**, only when local verification is
   complete, and land it with a merge commit once its required checks are
   green on an up-to-date branch (merge `dev` into the branch to catch up).
   That merge commit is the stabilisation event.
4. **Immediately merge `dev` back into `agents`.** `agents` has normally moved
   on meanwhile, so this is a merge, not a fast-forward or a reset. It is how
   the stabilisation fixes reach `agents`. Then delete the landed
   stabilisation branch. If anything on `agents` is broken, a **new**
   stabilisation effort begins with a new dated branch.

A direct `agents` → `dev` pull request is allowed only when `agents` already
passes the full local gate set and nobody else is pushing to it. An urgent
single fix may reach `dev` through its own short-lived hotfix branch and pull
request, and must then flow back to `agents` by merging `dev` into it. The
guide compares the three approaches.

*History.* Before 2026-09-30 the default was to stabilise on `agents` itself,
with a `merge-agents-to-dev-${DATE}` branch for larger backlogs. Stabilising on
`agents` made the pull request's head a moving target: every push by any agent
re-ran full CI on it. The `merge-agents-to-dev-*` name is retired; use
`agents-to-dev-<YYYY-MM-DD>`.

> [!IMPORTANT]
> **A stabilization campaign may never reach green by disabling or weakening a
> test.** Under any approach — and especially on an `agents-to-dev-*`
> stabilisation branch — tests must not be skipped, `#[ignore]`-d,
> `xfail`-ed, commented out, loosened in their assertions, or have their
> coverage narrowed to make the suite pass. Green must mean the suite genuinely
> passes as written. Weakening a test to land a merge converts a real failure
> into a silent one, which is exactly the outcome the gate exists to prevent
> (see also [Documentation Conventions](documentation-conventions.md) and the
> workspace policy that every mock must be justified). If a test is genuinely
> wrong, fixing or replacing it is a reviewed change with its own rationale, not
> a step in a merge.

**Reconciling divergence.** The promotion direction is always **source →
destination**, landed through a pull request into the destination once the
source is ready: `agents` → `dev` → `stable`. If a destination ever diverges from its source — `dev` has
commits `agents` does not, or `stable` has commits `dev` does not — reconcile by
**merging the destination back into the source** (`dev` into `agents`, or `stable`
into `dev`), never the reverse. That restores the source as a strict descendant
of the destination, so the source can again be promoted into the
destination once it is stable. The invariant to preserve is that the source
contains everything the destination has: after each promotion, the destination's
new tip is merged into the source (a fast-forward when the source has not
moved). Make that merge by first understanding what each side was doing:
see [Understand both sides before you merge](#understand-both-sides-before-you-merge).

**`dev` → `stable`.** A `merge-dev-to-stable-${DATE}` stabilization branch is
permitted with the same rules, but should be **rare**: `dev` is already assumed
stable because of its required gates, so promoting `dev` to `stable` is normally
a single pull request, not a stabilization campaign.

#### Retiring an In-Flight Stabilisation

> **Status:** ✓ Policy (operator decision 2026-10-26)

An `agents-to-dev-<date>` branch that has not landed may be **retired**: its
fixes are merged back into `agents`, its pull request is closed unmerged, and
a fresh `agents-to-dev-<new date>` branch is cut from `agents` later. This is
not the default. A red CI run or a refused merge is still fixed on the branch,
and the pull request stays open.

**When.** Only on an operator decision, recorded where the operator works. Two
cases justify it:

- a change that must land on `agents` first would invalidate the
  stabilisation, for example a migration flatten or another lineage reset that
  rewrites what the branch has verified;
- the stabilisation has gone stale, so the re-merge of `agents` it would need
  restarts it anyway (step 2 above).

**How.**

1. **Stop the stabilising session.** Whoever is stabilising the branch stops
   pushing to it and reports its final tip SHA. Confirm that the remote tip is
   that SHA before going on.
2. **Merge the branch into `agents`** with a normal merge commit, so that its
   fixes are kept. Never force-push either branch, and never reset `agents`.
   Where possible, do this before the change that forced the retirement lands,
   so that change is made over the fixes rather than against them.
3. **Close the pull request** with a comment that names the merge commit on
   `agents`, the reason, and the successor: its name if it exists, otherwise
   the condition for cutting it.
4. **Delete the branch**, after confirming that its tip is an ancestor of
   `agents`. This is the landed-branch rule with `agents` in place of `dev`. It
   is also required: a surviving branch whose tip is not in `dev` reads as "not
   landed" to the lookup in step 1, and agents would resume it.
5. **Cut the successor later**, from `agents`, once the condition in the closing
   comment holds. It is an ordinary new stabilisation (step 1); the retired
   one's fixes reach it through `agents`.

There is still only one stabilisation at a time: the successor is not cut until
the retired branch is merged and deleted. The procedure, with commands, is
[How To Promote `agents` to `dev` § Retiring a Stabilisation](./how-to-promote-agents-to-dev.md#retiring-a-stabilisation).

### Release Branches (exceptional)

A **release branch** may be cut from `dev` to stabilize a specific release by
**disabling or hiding still-in-development features**, so the release ships only
the completed subset. Unlike the promotion branches above, a release branch is
generally **not merged back** into `dev`: its feature-hiding and release-only
fixups are not wanted on the mainline. Any genuine fix made on a release branch
should be reconciled to `dev` **on its own** — cherry-picked or re-made as a
normal `dev`-based change — not by merging the whole divergent branch up.

Use release branches **only in exceptional circumstances.** The preferred
practice is **trunk-based development**: keep in-development features behind
**feature flags** (or otherwise inert on the mainline) so a release can be cut
directly from `dev`/`stable` without a divergent branch to maintain. Reach for a
release branch only when flag-gating a particular cut is genuinely impractical —
and the same rule applies as everywhere else: hiding a feature for a release must
never take the form of disabling or weakening its tests.

## Migration From a Legacy Default Branch

Existing repositories that still use a legacy default branch — `main` or
`master`, see [Legacy Default Branches](#migration-from-a-legacy-default-branch) — must migrate
intentionally according to their repository class. Read `main` below as "the
repository's legacy default branch, whichever of the two names it carries."

The final step is the same in every class and is **not** a matter of preference:
reconcile the legacy default branch into the mainline and delete it, per
[Retiring one](#retiring-one). A migration that stops short of that leaves the
repository with two plausible mainlines, which is the state this policy exists to
end.

For product repositories:

1. Create `stable` from the latest stable release commit.
2. Create `dev` from the current development baseline.
3. Set the GitHub default branch to `stable`.
4. Update branch protection rules.
5. Update CI workflow triggers from `main` to the appropriate combination of
   `stable`, `dev`, `staging`, `staging-*`, and `agents`.
6. Update documentation, workspace manifests, and automation that refer to
   `main`.
7. Retire `main` per [Retiring one](#retiring-one): reconcile it into `dev` with
   a merge commit pushed to `dev` only, then delete it. Until the deletion
   happens it must not be used as the canonical default, release, deployment, or
   development branch.

For specification repositories:

1. Create `latest` from the current specification baseline.
2. Set the GitHub default branch to `latest`.
3. Update CI workflow triggers from `main` to `latest`.
4. Update documentation, workspace manifests, and automation that refer to
   `main`.
5. Retire `main` per [Retiring one](#retiring-one): reconcile it into `latest`
   with a merge commit pushed to `latest` only, then delete it. Until the
   deletion happens it must not be used as the canonical spec branch. A CI
   trigger still listening on `main` is itself a reference that blocks the
   deletion — remove it in step 3, not afterwards.

For infrastructure repositories:

1. Create `live` from the current applied or intended operational baseline.
2. Set the GitHub default branch to `live`.
3. Update CI workflow triggers from `main` to `live`.
4. Update apply and deployment workflows so automatic applies run only from
   `live`, unless an emergency exception is documented in `AGENTS.md`.
5. Update documentation, workspace manifests, and automation that refer to
   `main`.
6. Retire `main` per [Retiring one](#retiring-one): reconcile it into `live` with
   a merge commit pushed to `live` only, then delete it. Until the deletion
   happens it must not be used as the canonical infrastructure branch, and it
   must not remain wired as a co-equal deploy or apply trigger beside `live` —
   an `on: push` filter naming both is the usual way a legacy default branch
   keeps deploying long after it stopped being the mainline.

For product-adapted third-party forks:

1. Create the product-named branch from the current adaptation baseline.
2. Set the GitHub default branch to the product-named branch when the fork is
   dedicated to that product.
3. Update CI workflow triggers, workspace manifests, dependency pins, and
   documentation to reference the product-named branch.
4. Document any intentional merge-commit workflow in `AGENTS.md`; otherwise,
   maintain the product-named branch by rebasing on upstream.
5. Keep upstream-tracking branches as needed, but do not put Metacraft
   product-specific changes on them. A fork's `main` or `master` is normally the
   upstream-tracking branch, and in that role it is retained, not retired — it
   is the upstream's branch, not a legacy default of ours. The exception in
   [Legacy Default Branches](#migration-from-a-legacy-default-branch) covers exactly this case.
6. If the fork additionally carries a `main` or `master` that is *not* tracking
   upstream — a Metacraft-side default left over from before the product-named
   branch existed — retire it per [Retiring one](#retiring-one). Say which of
   the two roles the branch has in `AGENTS.md`, because from the outside the two
   are indistinguishable and the next person will guess wrong.

## Reconciling Divergent Branches

Two branches of one repository sometimes end up holding work the other does not:
a hotfix on `stable`, an agent branch that was integrated in two places, two
long-lived deployment branches that drifted. This section says how to bring them
back together, because the obvious repair is the wrong one.

**Scope: this section is for two branches that both continue to exist
afterwards.** A legacy default branch (`main` or `master`) that is being retired
is a different case with a different recipe — see
[Which case you are in](#which-case-you-are-in) at the end of this section, and
[Retiring one](#retiring-one).

**Merge, then fast-forward both. Do not cherry-pick.**

1. Merge the divergent branch into the branch that should carry the history —
   the mainline for its class.
2. Push the mainline.
3. Fast-forward the other branch to the same commit.

Both branches then name the same commit, and the merge records that they were
reconciled and when.

**Why not cherry-pick.** A cherry-pick copies a change onto a new commit with a
new hash. The two branches then contain the same *work* under different
identities, so git cannot tell they agree: the next merge between them reports
conflicts on lines that were never actually in conflict, `git branch --contains`
is wrong about where a fix landed, and a bisect crossing the copy sees the change
twice. The divergence is not resolved, it is duplicated and hidden. A merge
records the relationship; a cherry-pick discards it.

Cherry-pick remains legitimate when a merge would carry changes that must *not*
travel — taking one fix from a release branch without the rest of it. That is a
deliberate choice with a reason, and the reason belongs in the commit message.

**Never resolve a divergence by force-pushing away the commits on one side.**
Everything on both sides is somebody's work, including your own from ten minutes
ago. Move it, do not delete it.

### Understand both sides before you merge

A reconciliation merge is a change in its own right, and usually the least
reviewed one: it lands directly (on `agents`, on a spec `latest`) or inside a
promotion whose review looks at features, not at the merge. So the person
making it does the review. **Before committing the merge, find out what each
side was trying to do, and check that the result does both.**

1. **List both sides.** `git log --format='%h %s' agents..dev` and
   `git log --format='%h %s' dev..agents` (or the pair you are reconciling).
   Read the messages, and the diffs of whatever touches an area the other side
   also touched.
2. **State each side's intent for every conflict** before resolving it, and
   resolve so both survive. Taking one side wholesale (`--ours` / `--theirs`)
   is a decision that the other side's change is unwanted; make it only when
   you know why, and say why in the merge message.
3. **Review the clean merges too.** A textually clean merge is not a
   semantically clean one. Look for what git cannot see: the same fix made
   twice in different ways, a rename or signature change on one side with a new
   caller on the other, version pins or lock entries moved in different
   directions, a CI trigger one side removed and the other re-adds, a test on
   one side asserting behaviour the other side changed. Checking only the files
   both sides touched is not enough; the break is usually in a file only one
   side edited.
4. **Know which change is newer in *design*, not only in time.** A fix that
   reached `dev` through a pull request is often reworked later on `agents`, or
   superseded by an owner decision recorded in a spec. The newer design
   generally wins a conflict, but a genuine fix that exists only on the other
   side must survive.
5. **Regenerate derived files** (lock files, generated inventories, counts)
   with their generator rather than hand-merging them, where a generator
   exists.
6. **Verify before pushing**: build, and run the tests covering the areas
   either side changed. If something fails, check the unmerged tip too, to
   separate breakage the merge introduced from breakage it inherited.
7. **Write the merge message for the next reader**: `Merge dev into agents`,
   then how each conflict was resolved and why, and what was verified at which
   commit.

If you cannot tell what one side intended, stop and ask its author rather than
guess. A wrong resolution in a reconciliation merge is hard to find later,
because nobody reviews the merge commit as a change.

### Which case you are in

Step 3 above — fast-forward the other branch to the same commit — is correct
precisely because **both branches are staying**. They are both real branches
with ongoing jobs to do, so after the reconciliation they should name the same
commit and neither is behind the other.

That reasoning does not carry over to a branch that is on its way out. When the
divergent branch is a **legacy default branch (`main` or `master`) being
retired**, there is no "other branch" to leave in a good state — it is about to
be deleted. The merge goes to the mainline **only**, and the legacy branch is
then deleted. See [Retiring one](#retiring-one) for the full procedure and the
reference check that gates the deletion.

| | Both branches survive | Legacy default branch being retired |
| --- | --- | --- |
| Examples | `stable` and `dev`; `agents` and `dev`; `staging` and `staging-public` | `main` or `master` alongside `dev` / `latest` / `live` / the fork branch |
| Merge into | the branch that should carry the history (the class mainline) | the mainline |
| Push to | both branches | **the mainline only** |
| Fast-forward the other branch? | **Yes** — that is the point | **No** — never, in either direction |
| End state | two branches naming the same commit | one branch; the other is deleted |

**Do not read the retirement case as a special case of this section.** It is the
same *diagnosis* — two refs holding work the other does not — with a deliberately
different *treatment*, because the goal differs: this section restores agreement
between two branches, retirement removes one of them. Applying step 3 to a
branch scheduled for deletion re-establishes exactly the second source of truth
the retirement exists to eliminate, and it is the single most likely way to get
this wrong, because the fast-forward looks tidy and leaves everything green.

**An accidental push to a not-yet-retired legacy default branch** — from habit,
from a tool defaulting to the GitHub default branch, or from an agent — is
repaired by the retirement procedure, not by this one: merge it into the class
mainline, push the mainline, and leave the legacy branch for deletion. The push
was still a policy violation and the fix is not to pretend otherwise, but the
*history* is reconciled rather than rewritten.

### Retiring one

The eight references above land here, and line-for-line this is what they already
commit to. Nothing in it is new policy; it is the procedure those callers name,
assembled in one place so a migration cannot stop half-way by accident.

1. **Reconcile into the mainline only.** Merge the legacy default branch into the
   repository's mainline — `dev`, `latest`, `live`, or the fork branch — with a
   merge commit pushed to **that branch alone**. The legacy branch does not
   receive the merge back: it is about to cease existing, so leaving it in a good
   state is work spent on a branch nobody will read.
2. **Check that nothing still references it**, and treat that check as the gate
   rather than as a courtesy. At minimum: the repository's own default-branch
   setting, every workflow's `push`/`pull_request` branch filter, any
   `branch = "..."` in a workspace manifest fragment, submodule and flake inputs
   that pin a branch name, and the branch-protection or ruleset entries that name
   it. A filter naming a branch that no longer exists produces **no error and no
   run**, which is the failure this step exists to catch and the reason the
   deletion is gated on the check rather than followed by it.
3. **Lift the deletion guard deliberately, once.** The baseline in
   [`branch-protection-policy.json`](./branch-protection-policy.json) sets
   `allowDeletion: false` for **every** branch in **every** repository class, so a
   legacy branch cannot be deleted while the baseline applies to it. Lifting it is
   a deliberate, recorded act scoped to the one branch being retired, and it is
   restored immediately afterwards. A repository that leaves deletion enabled has
   traded a one-time migration step for a standing hazard.
4. **Delete the branch, then confirm it is gone on the remote** rather than only
   locally — a local delete leaves the remote default unchanged and the two
   plausible mainlines intact, which is the state this section exists to end.

**Until the deletion lands, the repository has two plausible mainlines**, and every
reference above says so. That is the condition being removed; a migration that
reconciles but does not delete has not reduced it.

*One point is deliberately left to the operator rather than settled here:* whether
step 2's reference check should be a script in `metacraft-github-actions` alongside
`assert-workflow-triggers` — which already fails when a workflow's branch filter
names a branch the repository does not have, and is the closest existing precedent
— or a manual checklist run once per migration. The check's *content* is fixed by
the list above either way; only its mechanism is open.

## Compliance Matrix

| Repository class | Check | Requirement |
| ---------------- | ----- | ----------- |
| Product repo | Default branch | GitHub default branch is `stable`. |
| Product repo | Stable release | Latest stable release commit is reachable from `stable`. |
| Product repo | Development baseline | `dev` exists and required CI is expected to pass. |
| Product repo | Feature branch base | New feature branches start from `dev`. |
| Product repo | Dev history | Pull requests land on `dev` as a merge commit, after their required checks pass on an up-to-date branch (strict): the tested merge, with the reviewed commits unchanged as its second parent. |
| Product repo | Dev inflow | `dev` receives only `agents-to-dev-<date>` promotion pull requests and rare hotfix pull requests; agent feature branches land on `agents`. Pull requests open against `dev` on 2026-09-30 are grandfathered. |
| Product repo | Deployment branches | Deployable repos use `staging` or `staging-*` for CI deployments. |
| Product repo | Online-resource branches | Product repos with embedded websites or documentation sites expose unprotected direct-push publication branches (`live-marketing-website`, `live-docs`) that trigger only lightweight site deployment and doc-sync workflows, decoupling content publication from `dev` and `stable` code gates. |
| Product repo | Concurrent work | `agents` is used only for high-churn shared integration and promotes to `dev` through one `agents-to-dev-<YYYY-MM-DD>` stabilisation branch at a time and its pull request, where the full required CI runs. `dev` is merged back into `agents` immediately after each promotion, and the landed branch is deleted. A stabilisation the operator retires is merged into `agents` with a merge commit, its pull request is closed with a comment naming that commit and the successor, and its branch is deleted. |
| Product repo | `agents` CI | No workflow triggers on `agents` (push or pull-request base). Its gates are the local pre-commit checks, enforced by the reprobuild push gateway where it is wired. |
| Product repo | Test scope | Changes landing on `agents` run the tests their author selects for the change, unless `AGENTS.md` asks for more; complete suites run on the `agents-to-dev-<date>` stabilisation branch, where failures are fixed forward. |
| Specification repo | Default branch | GitHub default branch is `latest`. |
| Specification repo | Update flow | Updates are pushed to `latest` promptly with eager synchronization. |
| Specification repo | Branch count | No long-lived product, staging, or release branches exist for normal spec work. |
| Infrastructure repo | Default branch | GitHub default branch is `live`. |
| Infrastructure repo | Operational state | `live` is the source of truth for applied or intended infrastructure state. |
| Infrastructure repo | Branch count | No long-lived `dev`, `stable`, `staging`, release, or environment branches exist for normal infra work. |
| Third-party fork | Adaptation branch | Product-specific changes live on a product-named branch such as `codetracer`. |
| Third-party fork | Upstream tracking | Upstream branch names are used only for tracking upstream, not for product-specific Metacraft changes. |
| Third-party fork | History model | Product-named branches are rebased unless `AGENTS.md` explicitly allows merge commits because upstream merge is not intended. |
| All repos | Strict required checks | Every PR-gated mainline (`dev`, `stable`, `live`) requires its checks on an up-to-date branch (strict). No merge queue, unless the repository opted into one with a documented reason. |
| All repos | `merge_group` triggers | Optional. Required only in a repository that opts into a merge queue, and then in place before the queue is enabled. |
| All repos | Landing method (PR-gated) | A pull request into a PR-gated mainline lands as a merge commit (`gh pr merge --merge`, or `--auto --merge`) once its checks are green on an up-to-date branch. It catches up by merging the mainline in, never by a rebase. In a Terraform repository, the CI plan comment is newer than the head commit. |
| All repos | Landing method (direct-push branches) | On a branch that accepts direct pushes (spec `latest`, fork branches), a pull request that can fast-forward is landed with `git push <remote> <pr-branch>:<target-branch>`. |
| All repos | Non-fast-forward | On a direct-push branch, the pull request branch is rebased onto the target and re-pushed by its owner, then it fast-forwards. Nobody force-pushes another contributor's branch. |
| All repos | Review record | After a fast-forward push, the pull request is confirmed `MERGED`, or explicitly commented with the landed SHA and closed. |
| All repos | Merge-method settings | Repositories restricted to rebase-merge are flagged for owner review, because that button rewrites reviewed SHAs. |
| All repos | Legacy names | No legacy default branch (`main` or `master`) survives migration, except a fork's upstream-tracking branch. |
| All repos | Legacy retirement | The reconciliation merge is pushed to the mainline **only**. The legacy default branch is never fast-forwarded to match, in either direction. |
| All repos | Legacy references | Before deletion, every `@main` / `@master` pin, flake input, manifest revision, CI trigger, and documentation link is repointed — searched across all repositories, for both names. |
| All repos | Divergence | Divergent branches that both survive are reconciled by merge and fast-forward of both, never by cherry-pick or by force-pushing away one side. |
| Tooling | Name coverage | Any check, ruleset, or sweep implementing this policy matches `main` **and** `master`. Matching only `main` does not satisfy this row. |

## Related Documentation

- [Repository Requirements](./repo-requirements.md) - repository-wide standards
- [CI Workflow Standards](./ci-workflow-standards.md) - workflow and CI trigger design; [choosing `runs-on` labels](./ci-workflow-standards.md#choosing-runs-on-labels-for-a-job); [optional `merge_group` triggers](./ci-workflow-standards.md#merge-queue-triggers-merge_group)
- [How To Promote `agents` to `dev`](./how-to-promote-agents-to-dev.md) - the agent-facing procedure for the `agents-to-dev-<date>` stabilisation branch
- [Code Quality Guidelines](./code-quality-guidelines.md) - review, testing, and commit expectations
