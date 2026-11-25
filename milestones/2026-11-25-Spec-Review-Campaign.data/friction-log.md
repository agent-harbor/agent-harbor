# Friction log

Append-only. One entry per point where a tool, spec, guide or prompt was wrong,
ambiguous, or missing a step. Feeds M7 (guide improvements, project-agnostic) and
M6 (tool and spec changes).

Entry format:

```
## <YYYY-MM-DD> <short title>
- Where: <tool / spec / guide / prompt, with path and section>
- What happened: <observed, with the evidence path>
- Expected: <what the text or tool promised>
- Category: tool-defect | spec-gap | guide-gap | prompt-gap | environment
- Project-agnostic? yes/no  (no = stays here; yes = candidate for the guide)
- Follow-up: <issue file, commit, or "none yet">
```

## Seeded from the clustering pass (2026-11-25)

## 2026-11-25 Justfile repomix recipes have rotted

- Where: codetracer-specs `Justfile` (`repomix-mcr`, `repomix-codetracer-algorithms`); agent-harbor `Justfile` and `platform/Justfile` patterns
- What happened: `repomix-mcr` globs a directory that now holds about 2.2M tokens; `repomix-codetracer-algorithms` lists `Architecture/RR-Backend-Architecture.md`, which does not exist; some agent-harbor patterns name `*.plan.org` and `.status.md` files that live under `milestones/` and so match nothing. `platform/specs/Review-Methodology.md` still says the billing bundle is 84K tokens; it is about 136K
- Expected: a recipe either produces its bundle or fails loudly
- Category: tool-defect
- Project-agnostic? yes: `ah bundle` already refuses a pattern that matches no file; ad-hoc recipes do not
- Follow-up: none yet. M2 replaces the recipes with `[bundles.*]` declarations

## 2026-11-25 Spec-review finding bounds are sized for small campaigns

- Where: `specs/Fleet-Balance/Issue-Hunting-Campaigns.md`, `fleet.balance.hunt.max-unconfirmed` (default 10)
- What happened: not yet measured. A spec-review campaign over a hundred clusters will hit the bound within the first wave
- Category: spec-gap (to be confirmed)
- Project-agnostic? yes
- Follow-up: measure in M8, see decision D5

## 2026-11-25 A single section can make a topic unreviewable

- Where: agent-harbor `specs/Credentials-Management.md`: 101K of its 141K tokens are the multi-account selection policy
- What happened: the topic `account-selection-policy` is 183K tokens and cannot be split by file
- Category: spec-gap (document too large for one reviewer)
- Project-agnostic? yes: "a spec that does not fit in a reviewable cluster is itself a finding"
- Follow-up: candidate guide item in M7; candidate issue in the owning specs repo

## 2026-11-25 Stale parallel checkouts silently mislead agents

- Where: `~/metacraft` (August copy) versus `~/m/dev`; `~/ah/dev/platform/specs` (July copy) versus the `agent-harbor/platform/specs` submodule; `~/metacraft/metacraft-dev-guidelines` (12 policies) versus `~/ah/dev/metacraft-dev-guidelines` (36)
- What happened: two clustering agents first read the stale copy. Only one noticed
- Category: environment
- Project-agnostic? yes: a bundle should record the commit of each file it packs, so a reviewer's finding names the revision it was made against
- Follow-up: M2 checks whether `ah bundle` records revisions

## 2026-11-25 A docs-only commit cannot run its hooks outside the dev shell

- Where: agent-harbor `.pre-commit-config.yaml` hooks (`cspell`, `prettier`, `markdownlint-cli2`) and the shared rule against `--no-verify`
- What happened: a plain shell failed with `Failed to run hook cspell: No such file or directory`, then `prettier`. `nix develop` evaluated the flake, auto-GC fired ("running auto-GC to free 66663329792 bytes") and looped for 25 minutes twice, because the host had 30 GiB free and the shell wanted 66 GiB. I stopped my own `nix develop` processes by PID. The commit finally ran with the pinned tools from the Nix store put on `PATH`
- Expected: committing a Markdown file should not need a 66 GiB build
- Category: environment, tool-defect (hook toolchain is all-or-nothing)
- Project-agnostic? yes: a docs-only commit should be able to run its documentation hooks with only those tools
- Follow-up: none yet. Candidate issue for the repository's hook configuration

## 2026-11-25 One config-file edit turned a docs commit into a build-gated commit

- Where: pre-commit disk floor (`AH_HOOK_MIN_FREE_DISK_GB`, default 42 GiB), which exempts only `specs/`, `docs/`, `milestones/`, `issues/`, `*.md`, `*.org`
- What happened: adding two words and an ignore pattern to `.cspell.json` made the commit refuse on a host with 30 GiB free. I did not lower the floor or sweep other worktrees' build directories. I reverted the config edit and used inline `cspell:ignore` and `cspell:disable` directives instead
- Expected: a spelling-dictionary change is documentation-class
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: none yet

## 2026-11-25 Spell-checking machine-generated inventories

- Where: `.cspell.json` applies to every committed Markdown file
- What happened: raw cluster inventories (paths from other repositories) produced about 300 unknown words
- Category: environment
- Project-agnostic? yes: generated inputs belong under an ignored path or carry a header directive
- Follow-up: raw cluster files now carry `<!-- cspell:disable -->`

## 2026-11-25 The managed git hooks and the resolved `repro` disagree

- Where: `repro hooks` post-checkout, on `git restore` in the new worktree
- What happened: the hook reported that the `repro` on `PATH` (0.1.3) generates a different hook contract than the one installed. It printed a re-anchor command and said not to use `--no-verify`. I did not run the re-anchor; the commit hooks themselves ran normally
- Category: environment
- Project-agnostic? no (specific to this workspace's tooling)
- Follow-up: re-anchor the worktree with the workspace's pinned `repro`, or confirm with the operator

## 2026-11-25 ah bundle: --repo ignored for paths, empty bundles reported as success (M2 probe)

- Where: `crates/ah-cli/src/bundle.rs` (`BundleArgs::run`, line 102; `unmatched_patterns`, line 334)
- What happened: with `--repo <path>` from another directory, the pilot cluster packed 87 bytes (two section comments) and exited 0; from inside the repository the same config packed 251744 bytes. A bundle whose patterns match nothing also exits 0
- Expected: `Configuration.md` § "Repository discovery" and `Spec-Writing.md` ("a bundle whose `include` or `primer` pattern matches no file is refused")
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: filed `open` (measured): `issues/2026-11-25-ah-bundle-resolves-its-patterns-against-the-current-directory-and-ignores-repo.org` and `issues/2026-11-25-ah-bundle-packs-a-bundle-whose-patterns-match-no-file-and-exits-zero.org`. The fix needs a Rust build and test run, which needs the dev shell; see the disk entries above

## 2026-11-25 ah bundle: no revision recorded per file

- Where: `ah bundle` output (markdown): `<!-- name — primer -->` then `## <path>` per file
- What happened: the packed file carries no repository commit, and a clean checkout and one with uncommitted edits pack identically
- Expected: a review finding names the revision it was made against (this campaign's rule); `Spec-Writing.md` does not promise it, so this is a gap rather than a defect
- Category: spec-gap
- Project-agnostic? yes
- Follow-up: propose in M6: a header with the repository head, a dirty flag and per-file blob ids

## 2026-11-25 Issue-file section order was learned from lint failures

- Where: `ah-lib/guides/Recording-Issues.md` and `ah-lib/specs/Issue-Files.md` (Required sections)
- What happened: my first draft put `* Confirmation` before `* Related` and omitted `* Evidence` and `* Related`; `ah lint` rejected it with six errors. A measured finding is `open`, and `* Confirmation` belongs to `provisional` records only, which is not obvious from the guide's lifecycle table
- Category: guide-gap
- Project-agnostic? yes: a one-line "section order" template in the guide's filing section would have avoided it
- Follow-up: candidate guide item in M7

## 2026-11-25 Free disk on the manager host is falling about 5 GiB per 20 minutes

- Where: `/nix` on m4 (`df -h /nix`): 65 GiB at the M1 check, 61, 60, 54, then 49 GiB free by the 21:27 monitor run
- What happened: the campaign has no build, `nix develop` or `ah` process running, so the consumption is from other sessions on the host. At this rate the 42 GiB pre-commit floor is crossed in under 40 minutes, after which every code commit and every cargo build on the host is refused
- Category: environment
- Project-agnostic? yes: a pre-commit floor that fires only at the moment of commit gives no earlier warning to the sessions that are consuming the space
- Follow-up: reported to the operator; the campaign itself only commits docs, which the floor exempts

## 2026-11-25 Free disk on the manager host fell below Nix's minimum (23 GiB)

- Where: `/nix` on m4, monitor run after the 38 GiB reading: 23 GiB free, 98% used (Nix's `min-free` is 32 GiB, the pre-commit code floor 42 GiB)
- What happened: no build, `nix develop`, cargo or campaign process is running and the cargo `target/` directories under `~/ah` and `~/m` are near zero. Read-only scan: `~/.cache` holds 77 GiB (`reprobuild` 39 GiB, `ah` 31.7 GiB), `~/Library/Caches` 10 GiB. `~/.cache/reprobuild` is the shared clones cache that every workspace's checkouts alternate to, so it must not be pruned
- Category: environment
- Project-agnostic? yes: free-space warnings that fire only at commit time come too late; the sawtooth (42 to 63 and back to 23 GiB in about two hours) points to a producer outside the campaign
- Follow-up: reported to the operator. Nothing was deleted

## 2026-11-26 The landing queue holds a docs-only push to agents for about 22 minutes

- Where: agent-harbor pre-push hook `remote-tip-current` / `clippy-push-gate`
- What happened: a fast-forward push of two `issues/*.org` files was refused with "the landing queue is landing on agents; retry in 22 min ... Nothing was linted", because a landing from another host held the queue. The branch is not behind (`git merge-base --is-ancestor origin/agents HEAD` holds)
- Expected: Recording-Issues says an issue is recorded when it is on the mainline of the owning repository and to push it immediately; a push that changes only issue files builds nothing, as the pre-commit disk floor already recognises
- Category: tool-defect (hook policy)
- Project-agnostic? yes: a queue meant to serialise builds should not hold pushes that touch only documentation
- Follow-up: retry scheduled; no bypass

## 2026-11-26 A push from a worktree inside an uninitialised workspace cannot pass the pre-push check

- Where: `repro check --mode=pre-push` (reprobuild 0.2.35) from agent-harbor's pre-push hook, in a worktree under `~/ah/dev` on m4, whose `workspace-projects.md` says "No projects have been initialized"
- What happened: after the landing queue released and a fresh worktree needed `git submodule update --init platform` before `cargo metadata` worked (so the clippy gate could see that the push touches no compiled file), `repro check` refused: "requires either `.repro/workspace-state.toml` or a <project> argument; neither was present at /Users/zahary/ah/dev". The remedy it prints, `repro workspace enable <project>`, changes the shared workspace's recorded membership and checks out repos, which is not a campaign's call. I did not run it and did not use `--no-verify`
- Expected: Recording-Issues says a finding is recorded when it is on the owning repository's mainline and to push it at once
- Category: environment, guide-gap (the push route for a docs-only change from an uninitialised workspace is undocumented)
- Project-agnostic? partly: "a hook that needs workspace state should say which workspace to push from" is general; the workspace specifics stay here
- Follow-up: the two issues are landed by a session in an initialised workspace on arch (`~/ah/spec-review-fixes`, cut with `repro branch --unstable`)

## 2026-11-26 A fresh worktree's first push needs the platform submodule or the gate lints the whole workspace

- Where: agent-harbor `clippy-push-gate` ("`cargo metadata` failed, so what the push reaches is unknown -> whole workspace")
- What happened: the gate fell back to a whole-workspace clippy, which then tripped the 42 GiB cargo disk guard on m4, for a push of two `.org` files. After `git submodule update --init platform` (25 MB) it correctly reported "changes no file a workspace member compiles -> nothing to lint"
- Category: tool-defect (the fallback is the most expensive answer to an unanswerable question)
- Project-agnostic? yes: a gate that cannot classify a push should say what to initialise before it starts a build
- Follow-up: none yet
