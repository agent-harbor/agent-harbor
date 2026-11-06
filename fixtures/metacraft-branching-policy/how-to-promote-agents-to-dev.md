# How To Promote `agents` to `dev`

> **Status:** ✓ Procedure in effect (operator direction 2026-09-30) |
> ⚠ Test certificates work, but no repository enacts a policy yet, so nothing
> requires one, and CI does not consume them (see [Step 3](#3-stabilise-locally))
>
> **Audience:** agents. Humans follow the same procedure; the imperative voice
> is addressed to the agent doing the work.

This guide is the procedure for landing the work integrated on a product
repository's `agents` branch into its mainline `dev`. The policy it implements
is [Branching Policy § The `agents` → `dev` → `stable` Promotion
Workflow](./branching-policy.md#the-agents--dev--stable-promotion-workflow).
Where this guide and the policy disagree, the policy is authoritative. Report
the disagreement.

---

## Why It Works This Way

- **CI capacity is the scarce resource.** Windows has two runner slots and
  macOS few. Every CI run that only confirms what an agent could have learned
  locally takes one of those slots from somebody else.
- **Stabilisation happens locally, on a branch cut from `agents`.** Agents
  debug and verify on their own machines, and the fixes are ordinary commits
  on the stabilisation branch. Nothing on that branch runs CI until the single
  pull request into `dev` is opened.
- **There is no CI on `agents`** (policy of 2026-09-29, see
  [`agents` Has No CI: Local Gates Only](./branching-policy.md#agents-has-no-ci-local-gates-only)).
  The stabilisation branch inherits that: pushes to it start no workflow.
- **One promotion, one pull request, one CI verification.** `dev` receives the
  promotion pull request, plus the rare hotfix. It does not receive a pull
  request per feature. That is why `dev` needs no merge queue (see
  [Landing on PR-Gated Mainlines](./branching-policy.md#landing-on-pr-gated-mainlines)).
- **Target state: CI does almost no work.** With test certificates
  (reprobuild-specs
  [Test-Certificates.md](../../reprobuild-specs/Test-Certificates.md)), an
  agent obtains signed proof, per platform, that the required suite passes on
  the exact content before it pushes. The push gateway's `pre-receive` hook
  verifies it (Sovereign-CI-Fleet milestone P6), and the promotion pull
  request's CI verifies certificates instead of re-running the suite (P3).
  That is not implemented yet. Today CI re-runs everything on the promotion
  pull request, which is one more reason to open it only once.
- **One stabilisation branch at a time, found by name.** Concurrent agents
  converge on the same dated branch because the first thing each one does is
  look for it, and the first one to find none creates and pushes it at once.

## Where Work Lands

| Work | Lands on | How |
| ---- | -------- | --- |
| An agent's feature or fix branch (e.g. `codex/*`, `claude/*`) in a product repository | `agents` | Push or merge into `agents`. **Not** a pull request into `dev`. |
| Stabilisation fixes | the open `agents-to-dev-<date>` branch | Ordinary commits, pushed directly. |
| The promotion | `dev` | One pull request from `agents-to-dev-<date>`. |
| An urgent hotfix | `dev` | Its own short-lived branch and pull request ([approach C](#c-hotfix-a-single-urgent-fix)); it then flows back to `agents`. |

If the repository has no `agents` branch yet, create it from the tip of `dev`
(`git push origin origin/dev:refs/heads/agents`) and land there.

**Transitional (2026-09-30).** Pull requests that were already open against
`dev` on 2026-09-30 are grandfathered: they land normally. Everything new goes
to `agents`.

## The Procedure

The commands assume the repository's remote is `origin`, the working directory
is a checkout of the repository, and `gh` is authenticated for it.

### 1. Find or Create the Stabilisation Branch — First

Do this before any other work. The name is
`agents-to-dev-<YYYY-MM-DD>`, where the date is the day the branch was created,
in UTC (`date -u +%F`).

A stabilisation branch is **not yet landed** when either:

- its tip is **not** an ancestor of `origin/dev`, or
- it has an **open** pull request into `dev`.

List the ones that are not yet landed:

```bash
git fetch origin --prune
git ls-remote --heads origin 'agents-to-dev-*'

while read -r sha ref; do
  b=${ref#refs/heads/}
  pr=$(gh pr list --head "$b" --base dev --state open --json number --jq '.[0].number // empty')
  if [ -n "$pr" ] || ! git merge-base --is-ancestor "$sha" origin/dev; then
    echo "NOT LANDED: $b ${sha:0:12} ${pr:+PR #$pr}"
  else
    echo "landed:     $b ${sha:0:12}"
  fi
done < <(git ls-remote --heads origin 'agents-to-dev-*')
```

A branch that `ls-remote` lists but the fetch has not brought in makes
`git merge-base` fail with status 128. The loop then reports it as not landed,
which is the safe reading. Fetch again and re-run.

Then act on the result:

- **Exactly one not landed.** Check it out and contribute to it. Never start a
  second one in parallel. First check that its pull request, if any, was not
  closed without merging: if the `gh` line prints a number, stop and see
  [Failure Modes](#failure-modes) instead of contributing.

  ```bash
  B=agents-to-dev-2026-09-30   # the branch the loop reported
  gh pr list --head "$B" --base dev --state closed --json number,state --jq '.[] | select(.state == "CLOSED") | .number'
  git switch -c "$B" --track "origin/$B" 2>/dev/null || { git switch "$B" && git merge --ff-only "origin/$B"; }
  ```

- **Several not landed.** This is an anomaly. Contribute to the newest one (the
  last in `sort` order), and report the others by name, tip SHA and pull
  request number. Do not delete, merge or rename them yourself.
- **None not landed.** First finish any predecessor, then create a new one:

  1. *Finish a predecessor.* If a `landed` branch is still listed, the agent
     that landed it may not have completed [Step 5](#5-after-it-lands). Check
     that `agents` contains `dev`:

     ```bash
     git merge-base --is-ancestor origin/dev origin/agents || echo "agents is missing dev: do Step 5 first"
     ```

     If it does not, do Step 5 for that branch now, then continue.
  2. *Is there anything to promote?*

     ```bash
     git rev-list --count origin/dev..origin/agents
     ```

     `0` means `agents` holds nothing that `dev` lacks. Stop and report; there
     is nothing to promote.

     Then check whether the most recent promotion was
     [retired](#retiring-a-stabilisation). This prints the newest
     `agents-to-dev-*` pull request, with its last comment, only when it was
     closed without merging:

     ```bash
     gh pr list --base dev --state all --limit 30 --json number,headRefName,state,comments \
       --jq '[.[] | select(.headRefName | startswith("agents-to-dev-"))][0]
             | select(.state == "CLOSED") | {number, headRefName, last_comment: .comments[-1].body}'
     ```

     If it prints a retirement whose condition for cutting the successor does
     not hold yet, stop and report that instead.
  3. *Create and push it immediately*, from the current `origin/agents` tip,
     before doing any work, so that concurrent agents find it:

     ```bash
     B="agents-to-dev-$(date -u +%F)"
     gh api -X POST 'repos/{owner}/{repo}/git/refs' \
       -f ref="refs/heads/$B" -f sha="$(git rev-parse origin/agents)"
     git fetch origin "$B" && git switch -c "$B" --track "origin/$B"
     ```

     The API call creates the branch only if the name is free, and fails with
     `422 Reference already exists` otherwise. That makes creation atomic. On
     a 422, re-run the listing: if the existing branch is not landed, another
     agent created it a moment ago, so use it and report that. If it is a
     landed branch from earlier the same day that was never deleted, append
     `-2` (then `-3`) to the name and create again.

The branch is cut from `agents` **once**. It does not follow `agents`
afterwards.

### 2. What Goes on the Branch

- **Stabilisation fixes only**, as ordinary commits. New features keep landing
  on `agents`; they reach `dev` with the next promotion.
- **Never rebase the branch, never force-push it.** Other agents build on it,
  and a rebase rewrites every SHA they hold. The same reasoning is why pull
  requests into `dev` land only as merge commits: see
  [Repository Merge-Method Settings](./branching-policy.md#repository-merge-method-settings)
  and infra issue
  [2026-09-29-rulesets-allow-history-rewriting-merge-methods](../../infra/issues/2026-09-29-rulesets-allow-history-rewriting-merge-methods.md).
- **Merging `agents` in again is rare.** Do it only when an important fix has
  landed on `agents` that the stabilisation cannot do without:

  ```bash
  git fetch origin
  git merge origin/agents -m "Merge agents into $B: bring in <the fix>"
  ```

  This **effectively restarts the stabilisation**: it brings in every other
  commit that landed on `agents` since the cut, none of it verified. Say in the
  merge message which fix forced it. Do not re-merge `agents` routinely, and
  never merely to "stay current".
- **Never reach green by weakening a test.** No skipping, `#[ignore]`,
  `xfail`, commenting out, loosened assertions or narrowed coverage. See the
  rule in the
  [promotion workflow](./branching-policy.md#the-agents--dev--stable-promotion-workflow).
  A test that is genuinely wrong is fixed in its own reviewed change, with its
  own rationale.

### 3. Stabilise Locally

Everything in this step runs on machines you control. Nothing here should
start a CI job.

1. **Make sure the managed hooks are live.** After a `repro` upgrade the
   managed git hooks can point at a stale binary. Re-anchor them for the
   worktree you are in:

   ```bash
   repro hooks ensure --vcs "$(git rev-parse --show-toplevel)"
   ```

   Never commit or push with `--no-verify`.
2. **Run the full local gate set**, not only the pre-commit checks: the
   repository's pre-commit checks, then its complete test suites. Use what the
   repository declares. Typically:

   ```bash
   prek run --all-files        # or the repository's pre-commit just target
   just lint
   just test                   # the full suites, not a smoke subset
   repro test                  # in a reprobuild-managed repository
   ```

   Run them in the repository's dev environment (reprobuild's, or the flake's
   dev shell), so tool versions match CI.
3. **Cover every platform you can reach.** CI runs Linux x64 and arm64, macOS
   arm64 and Windows. Run the suites on each one available to you (another
   workstation, a VM). Record in the pull request body which platforms you
   verified and which you could not.
4. **Fix what breaks** with ordinary commits on the branch, and push them:

   ```bash
   git push origin "$B"
   ```

   Pushes to `agents-to-dev-*` run no CI. The branch pattern has its own class
   in [`branch-protection-policy.json`](./branch-protection-policy.json)
   (`agents-to-dev`): no required pull request, no required status checks,
   direct push allowed, deletion allowed, and `ciWorkflows:
   "pull-request-into-dev-only"`. No workflow may trigger on a push to it.
   CI runs only once the pull request into `dev` exists.
5. **Obtain test certificates where the repository supports them.** In a
   reprobuild-managed repository, run `repro certify` on each platform once the
   tree holds what you mean to land: **before committing** where you made the
   last fix, and on a checkout of that commit on the other platforms. Each run
   issues a daemon-signed certificate for that platform, bound to the **content**
   of the tracked files rather than to a commit. A commit that records exactly
   that content is covered without a second run, whatever its message. A merge or
   rebase that changes the content needs a new run. The certificate goes to the
   per-user local store. The managed `pre-push` hook then publishes it as a git
   note keyed by the tree, on `refs/notes/test-certificates/certificates`, for
   the commits a `git push` or `repro push` introduces. A certificate issued after
   its commit was pushed, which is the usual case on the other platforms, travels
   with a further `repro push` rather than a plain `git push`. `repro push` also
   certifies an uncovered tip. See the
   [Test Certificates guide](https://github.com/metacraft-labs/reprobuild/blob/agents/docs/user-guide/test-certificates.md).

   What exists today and what does not:

   | Piece | Status |
   | ----- | ------ |
   | `repro certify` / `repro test`: content-bound issuance, signing, the local store, verification, notes keyed by tree | ✓ (Test-Certificates TC-8a … TC-8j) |
   | `repro push` certifying by content, and the pre-commit and pre-push gates, read from the `[certificate_policy]` a repository's `repro.lock` records | ✓, but no repository enacts a policy yet, so nothing requires a certificate (checked 2026-11-01, at each workspace repo's checked-out `repro.lock`) |
   | `repro ci plan`: the per-platform skip/run decision CI would use (`reprobuild.ci-plan.v2`) | ✓ core; ☐ no workflow calls it |
   | CI skipping certified work on the promotion pull request (Sovereign-CI-Fleet P3) | ☐ |
   | Push gateway `pre-receive` requiring certificates on pushes (P6) | ☐ The gateway is not attached to any real checkout (Push-Gateway-Wiring PG-*) |

   So today a certificate is evidence for the reviewer, not a CI skip. Mention
   the certified platforms in the pull request body anyway.

### 4. Open the Single Pull Request Into `dev`

Open it only when Step 3 is complete: every suite passes on every platform you
could reach. Once the pull request exists, **every push to the branch runs
full CI** (the `pull_request` event). Batch fixes, and do not open a draft
pull request as a placeholder. The branch itself is what other agents find.

1. **Bring the branch up to date with `dev`.** `dev` requires its checks on an
   up-to-date branch (strict), so a stale branch cannot land:

   ```bash
   git fetch origin
   git merge-base --is-ancestor origin/dev HEAD || git merge origin/dev -m "Merge dev into $B"
   ```

   Re-run the local gates if the merge brought anything in, then push.
2. **Open the pull request:**

   ```bash
   gh pr create --base dev --head "$B" \
     --title "Promote agents to dev ($B)" \
     --body "Stabilisation of agents cut at <sha>. Verified locally on: <platforms>. Not verified: <platforms>. Certificates: <yes/no, platforms>."
   ```

3. **Land it** once the required checks are green and the branch is up to
   date:

   ```bash
   gh pr merge "$B" --merge          # or arm it now: gh pr merge "$B" --auto --merge
   ```

   The result is a **merge commit** on `dev`. Its first parent is the previous
   `dev` tip and its second parent is the stabilisation branch tip. That merge
   commit is the stabilisation event in `dev`'s first-parent history. Its tree
   is the one CI tested, because the checks ran on the up-to-date merge.

   Never `--admin` (refused anyway under
   [No Bypass](./branching-policy.md#no-bypass)), never `--squash`, never
   `--rebase`. In a repository that has opted into a merge queue, use
   `gh pr merge "$B" --auto` and the queue lands it.

### 5. After It Lands

Do this immediately, in the same session that landed the pull request.

```bash
gh pr view "$B" --json state,mergeCommit        # state must be MERGED
git fetch origin
git switch agents 2>/dev/null || git switch -c agents --track origin/agents
git merge --ff-only origin/agents
git merge origin/dev -m "Merge dev into agents after promoting $B"
```

- **Merge `dev` back into `agents`.** `agents` has normally moved on since the
  cut, so this is a real merge. It is how the stabilisation fixes reach
  `agents`. Do not reset `agents` to `dev`, and do not rebase it. If nothing
  was pushed to `agents` meanwhile, git fast-forwards instead, which is
  equivalent.
- **Resolve conflicts on `agents`.** A conflict here is a stabilisation fix
  meeting newer work on the same lines. Run the local pre-commit checks, then
  push:

  ```bash
  git push origin agents
  ```

- **Delete the landed branch**, after confirming it is contained in `dev`:

  ```bash
  git merge-base --is-ancestor "origin/$B" origin/dev && git push origin --delete "$B"
  ```

- **If `agents` is now broken**, which is likely when a lot landed on it during
  stabilisation, a **new** stabilisation effort begins at
  [Step 1](#1-find-or-create-the-stabilisation-branch--first), with a new dated
  branch. Never reuse or revive a landed one.

## Approaches

### A. Dated Stabilisation Branch (Default)

The procedure above.

- **When:** every promotion, unless B or C applies.
- **Why it is the default:** `agents` keeps accepting work while the branch is
  stabilised, and the state being stabilised stops moving. The pull request's
  head changes only when a stabilisation fix is pushed, so CI runs once per
  deliberate push, not once per unrelated landing on `agents`. Concurrent
  agents find the branch by name and converge on it.
- **Pitfalls:**
  - Starting a second branch because you did not look first.
  - Re-merging `agents` routinely. Each re-merge restarts the stabilisation.
  - Opening the pull request before local verification is complete. Every
    later push is a full CI run.
  - Skipping Step 5. The stabilisation fixes then never reach `agents`, and
    the next promotion fixes them again or conflicts with them.

### B. Direct `agents` → `dev` Pull Request

- **When:** only if `agents` already passes the full local gate set on every
  reachable platform, **and** nobody else is pushing to `agents`. Confirm the
  second condition from recent pushes (`git log -5 --format='%h %cr %an' origin/agents`)
  and from the coordination channel you work in.
- **How:** Steps 3–5 with `--head agents` instead of the stabilisation branch.
  Nothing is deleted afterwards.
- **Why A is preferred:** the pull request's head is `agents` itself. Every
  push by any agent then re-runs full CI on the pull request, and can land
  unverified work in `dev` together with the verified state. The "nobody is
  pushing" condition cannot be enforced, only observed.
- **Pitfalls:** a push to `agents` between the last local run and the merge
  lands untested; with strict checks it also resets the pull request's CI.

### C. Hotfix a Single Urgent Fix

- **When:** one fix must reach `dev` now (a broken `dev`, a security fix, a
  release blocker) and cannot wait for a promotion.
- **How:** a short-lived branch from `dev` (`hotfix/<topic>`). Cherry-pick the
  fix onto it if it already exists on `agents` (`git cherry-pick -x <sha>`,
  which records the source SHA), or write it there. Open its own pull request
  into `dev`, verify locally first, and land it with `gh pr merge --merge`.
  Say in the pull request body why a promotion could not wait.
- **It must flow back:** immediately merge `dev` into `agents`, as in
  [Step 5](#5-after-it-lands). If a stabilisation branch is open, it picks up
  the hotfix when it merges `origin/dev` before landing (Step 4.1).
- **Pitfalls:** a cherry-pick is a second commit with the same change. Git
  merges an identical change cleanly, but a fix that was later amended on
  `agents` conflicts. Never use C for more than one fix, or to promote a
  feature.

## Retiring a Stabilisation

Do this only on the operator's direction (policy:
[Retiring an In-Flight Stabilisation](./branching-policy.md#retiring-an-in-flight-stabilisation),
operator decision 2026-10-26). It applies when a change that must land on
`agents` first, such as a migration flatten, would invalidate the
stabilisation, or when the stabilisation has gone stale. It is not the answer
to red CI: that is fixed on the branch.

1. **Stop the stabilising session.** Ask whoever is stabilising `$B` to stop
   pushing and to report its final tip SHA. Check that the remote matches:

   ```bash
   git fetch origin
   test "$(git rev-parse "origin/$B")" = "<reported sha>" || echo "tip moved: ask again"
   ```

2. **Merge it into `agents`**, normally before the change that forced the
   retirement lands, so that change is made over the fixes. Resolve conflicts
   on `agents` and run the local pre-commit checks, as in
   [Step 5](#5-after-it-lands). Never force-push and never reset `agents`.

   ```bash
   git switch agents 2>/dev/null || git switch -c agents --track origin/agents
   git merge --ff-only origin/agents
   git merge "origin/$B" -m "Merge $B into agents: retire the stabilisation (<reason>)"
   git push origin agents
   ```

3. **Close the pull request** with a comment naming the merge commit, the
   reason, and the successor branch, or the condition for cutting it when it
   does not exist yet:

   ```bash
   gh pr close "$B" --comment "Retired by operator decision: <reason>. Fixes merged into agents in <merge sha>. Successor: <agents-to-dev-date, or: cut from agents once <condition>>."
   ```

4. **Delete the branch**, after confirming it is contained in `agents`.
   Otherwise the listing in Step 1 keeps reporting it as not landed, and other
   agents resume it.

   ```bash
   git fetch origin
   git merge-base --is-ancestor "origin/$B" origin/agents && git push origin --delete "$B"
   ```

5. **Cut the successor later**, through [Step 1](#1-find-or-create-the-stabilisation-branch--first),
   once the condition in the closing comment holds. Until then, an agent asked
   to promote reports the retirement instead of cutting a branch.

## Failure Modes

| Situation | What to do |
| --------- | ---------- |
| `dev` moved while you were stabilising | Merge `origin/dev` into the stabilisation branch (`git merge origin/dev`). This is not a re-merge of `agents`: `dev` is already verified, so it does not restart the stabilisation. Re-run the local gates if it brought changes into code you touched. It is required before landing anyway, because the checks are strict. |
| An important fix landed on `agents` during stabilisation | Merge `origin/agents` in only if the stabilisation cannot do without it, and accept that this restarts the stabilisation (Step 2). Otherwise leave it for the next promotion. |
| CI on the pull request is red, or the merge is refused | Reproduce it locally, fix it on the stabilisation branch, push. The pull request stays open. Do not close it and open another; only the operator retires a stabilisation (see [Retiring a Stabilisation](#retiring-a-stabilisation)). |
| The operator retires the stabilisation (a change must land on `agents` first, or it has gone stale) | Follow [Retiring a Stabilisation](#retiring-a-stabilisation): merge the branch into `agents`, close the pull request with a comment naming the merge commit and the successor, delete the branch, and cut the successor later. |
| Another agent created a same-day branch concurrently | The atomic create in Step 1 lets only one creation succeed. Use the branch that exists (pushed first), and report that there was a race. |
| Several stabilisation branches are not landed | Contribute to the newest, and report the others. |
| A predecessor landed but `agents` does not contain `dev` | Do Step 5 for the predecessor before anything else. |
| The pull request was closed without merging | If the closing comment records a retirement, finish any step of [Retiring a Stabilisation](#retiring-a-stabilisation) left undone (the branch merged into `agents`, then deleted). Otherwise the branch is still "not landed" by definition. Report it. Do not reopen or delete it without direction. |
| Someone pushed feature work to the stabilisation branch | Report it. Feature work belongs on `agents`. Do not revert another agent's commit without direction. |

## Landing Rules for Every Pull Request Into a Mainline

- **Terraform repositories:** before merging, check that the plan comment CI
  posted on the pull request is newer than the head commit. Plan comments are
  edited in place, so a stale comment can describe a previous head:

  ```bash
  gh pr view <N> --json commits --jq '.commits[-1].committedDate'
  gh pr view <N> --json comments --jq '.comments[] | select(.body | test("Plan")) | .updatedAt'
  ```

  If the comment is older than the head commit, wait for the new plan.
- **Never `--no-verify`.** A hook that fails after a `repro` upgrade is fixed
  with `repro hooks ensure --vcs <worktree>`, not skipped.

## Related Documentation

- [Branching Policy](./branching-policy.md): the `agents` branch, the
  promotion workflow, landing on PR-gated mainlines, reserved branch names.
- [`branch-protection-policy.json`](./branch-protection-policy.json): the
  `agents` and `agents-to-dev` branch classes.
- [CI Workflow Standards § No CI on `agents`](./ci-workflow-standards.md#no-ci-on-agents).
- reprobuild-specs:
  [Test-Certificates.md](../../reprobuild-specs/Test-Certificates.md),
  [Push-Gateway-Wiring-And-Policy.md](../../reprobuild-specs/Push-Gateway-Wiring-And-Policy.md),
  [Sovereign-CI-Fleet-And-GOSTI-Substrate.milestones.org](../../reprobuild-specs/Sovereign-CI-Fleet-And-GOSTI-Substrate.milestones.org)
  (P3, P5, P6).
