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

## 2026-11-26 Step 3 ("not already planned") does not say whether a plan on another branch or in another repository counts as the home

- Where: ah-lib/guides/Recording-Issues.md § "Before filing" step 3; ah-lib/guides/Provisional-Issues.md § "Check it before you file it" step 3
- What happened: the rotted `repomix-*` recipes (codetracer-pm, agent-harbor, platform) are listed as work to do in the campaign milestone M2 ("Replace or retire the rotted `repomix-*` Justfile recipes"), which sits on the `campaign/spec-review-fleet` branch and not on any tracker's mainline. Step 3 says a finding with a plan home is not an issue and its evidence goes to the plan; Provisional-Issues adds that this holds "measured or not". The plan is in another repository than two of the three owners and is not landed, so no one searching the owning tracker would find it. I filed the three records (the manager's instruction) and linked the plan under `* Related`, but the guides gave no rule for this case
- Expected: a stated answer: does a plan count when it is unlanded, or in a different repository from the defect, or when it names the defect only as "found in the clustering pass"?
- Category: guide-gap
- Project-agnostic? yes: any campaign that plans cross-repository cleanup has this
- Follow-up: records filed with the plan linked; the guide needs a sentence saying the plan must be reachable from the owning tracker's mainline, or the evidence goes to it

## 2026-11-26 The bar has no home for a finding about whether a document can be reviewed, and "file it provisional" overruled the check

- Where: ah-lib/guides/Provisional-Issues.md § "Writing a provisional issue" (kind table), § "Check it before you file it" ("The bar")
- What happened: the finding that `specs/Credentials-Management.md` § "Multi-Account Selection Policy" is about 108K of its 149K tokens, so the account-selection topic (with Account-Selection-Test-Strategy.md) is about 211K tokens and cannot be reviewed as one unit, has no kind in the table (the closest, `design`, is about wrong results or avoidable cost with an alternative) and the bar speaks only of implementers and users. A fresh reader (given the claim, citations, bar and tables, none of my reasoning) upheld every measured fact (within 1 to 2 percent), found nothing that defeated it, and concluded it does not clear the bar: it would be `design`, `low`, a proposed correction. Per the guide I did not file it, although the manager's instruction was to file it provisional. The guide says below the bar goes on "a list of proposed corrections for that document ... as a single edit" but does not say where that list lives or who receives it
- Expected: either a kind and a bar for findings about the review tooling's own tractability (size of the reviewable unit), or an explicit statement that they are proposed corrections, plus where a proposed-corrections list is kept
- Category: guide-gap
- Project-agnostic? yes: spec-review campaigns will meet oversize documents in every project
- Follow-up: not filed; reported to the manager with the measured figures. A proposed-corrections list location is needed

## 2026-11-26 Step 4's "the claim in a sentence or two" cannot carry a measured, multi-part claim without carrying the conclusion

- Where: ah-lib/guides/Provisional-Issues.md § "Check it before you file it" step 4
- What happened: the checker brief had to state three quantities, the section boundary and "which makes the topic unreviewable". The last part is the conclusion the checker is meant to test, and I had to state it as the claim. I kept my own reasoning out and the reader still ended at a different answer from the finder, which is what the step is for; but a one-or-two-sentence limit forced a longer claim and the guide says nothing about how to phrase the conclusion neutrally (as a question)
- Expected: guidance to give the claim as a question or as a falsifiable statement of fact, and the conclusion to be judged separately
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none yet

## 2026-11-26 Where the file goes is answered three ways for agent-harbor and platform, and the format is not specified for a sub-repository's tracker

- Where: ah-lib/specs/Issue-Files.md § "Repository Ownership" and § "The `:status:` Vocabulary"; ah-lib/guides/Recording-Issues.md § "Where the file goes", "One file per issue"; agent-harbor-pm README deviation register
- What happened: (1) Issue-Files.md says this workspace has two issue directories, `issues/` (52 files) and `platform/issues/` (1 file, "fixed 2026-10-01"). Measured at `bc80c80cb7`/`ff3ae0f`: agent-harbor `issues/` has about 1,121 `.org` files, platform `issues/` has 8 `.md` files (Markdown table, `Status | open`), and `agent-harbor-pm` has 76 more under `issues/`, including `platform-*` ones; its README register says agent-harbor's in-repo `issues/` is "not a settled deviation - needs the owner's decision. Until then, search both places". The operator rule in the campaign milestone ("its own issues/ folder or its -pm repository, whichever that repository uses") settled it for me: agent-harbor and platform both use their own `issues/`, but no guide says what to do when the pm register and the practice disagree. (2) Recording-Issues.md says `.org`, Issue-Files.md says `.org` and `ah lint issues/`, but platform's tracker is Markdown with no lint; I followed the tracker's own format (`.md`). (3) `:observed_in:` is `<repo> @ <short sha>`, one token pair; a measurement of platform's Justfile and doc was only possible from the agent-harbor tree that pins it, so two commits matter. I put the platform sha first and named the parent in the same cell, which is outside the format. (4) A "defect spanning two repositories gets one file in each, each describing only its own half" does not say whether the same fault in two repositories' Justfiles is one defect (two files) or two (I filed two and cross-referenced)
- Expected: a rule for sub-repo trackers (format and lint), for a register that says "undecided", and for an observed-in that needs a parent commit
- Category: guide-gap, spec-gap
- Project-agnostic? partly: placement and format for a nested tracker, yes; the agent-harbor counts stay here
- Follow-up: none yet. Issue-Files.md's counts (52 and 1) are stale at this commit

## 2026-11-26 No definition of "tokens" for a size claim: four methods gave four numbers for one bundle

- Where: specs/CLI/ai-workflow.md `ah bundle --max-tokens`; platform specs/Review-Methodology.md § 4; ah-lib/guides/Provisional-Issues.md (no method)
- What happened: for platform's `billing-commercial` bundle the document says 83,792; the clustering pass said about 136K; bytes/4 of the files at `bc80c80cb7` is 154,746; repomix 1.14.0's own count is 142,310. For `repomix-mcr` the clustering pass said about 2.2M and repomix measured 3,759,743 (later checkout, 152 commits ahead). Each figure was made honestly; none states a commit or a tokenizer. A filed record can quote only its own measurement, and the reader cannot tell growth from a different method
- Expected: one named counting command per budget (the `--max-tokens` option names none), and every quoted size carrying the commit and the command
- Category: spec-gap, guide-gap
- Project-agnostic? yes: any size budget needs a defined unit
- Follow-up: recorded in the Review-Methodology issue ("state the commit and the counting command"); `ah bundle` should report the count it uses

## 2026-11-26 A plain clone filed three issues in minutes where the working checkout's hooks held a docs-only push for 22

- Where: Provisional-Issues.md § "Before a review starts" ("Check that you can file"); agent-harbor pre-push hook and landing queue
- What happened: the guide says to check that you can write to the tracker's mainline but not how, when the campaign worktree's hooks refuse. Filing from a `mktemp -d` plain clone (no managed hooks) and pushing by fast-forward to `agents` (agent-harbor, platform) and `latest` (codetracer-pm) succeeded at once, three tries not needed; no landing queue message appeared. That is the route the manager asked for, and it is in no guide. It also means the queue and the pre-push gate exist only as client hooks: a plain clone bypasses them without `--no-verify`
- Expected: the guide names the sanctioned route (fresh plain clone, path-limited commit, fast-forward push) for record-only changes, and says whether the queue is meant to apply to them
- Category: guide-gap, environment
- Project-agnostic? partly: the "plain clone for a record-only push" route is general; the queue is agent-harbor's
- Follow-up: none yet

## 2026-11-26 A fix session's agent was killed from outside and nothing told the manager

- Where: `arch:fix-ah-bundle@spec-review` (claude under `ai --ah-lite`), about 02:15 EET
- What happened: the pane showed `Error: Process exited with non-zero status: 143` and "Resume this session with: claude --resume <id>"; the window dropped to a bare shell. The manager learned of it only on the next monitor run, 15 minutes later, from a pane that looked idle. Who sent the SIGTERM is unknown (not the manager, which kills only its own PIDs). `fleet-campaign relaunch --resume` refused ("the pane is at a shell and no 'ai <agent>' command line is known; relaunch it by hand"), so the session was resumed by typing `ai claude --resume <id>` into the window, then steered with `fleet-campaign send`. The interrupted test build had to be restarted
- Expected: a manager-owned window whose agent dies is reported as FINAL/DEAD by the watcher, and `relaunch --resume` handles the shell-prompt case it already detects
- Category: tool-defect (`fleet-campaign relaunch`), environment (the SIGTERM)
- Project-agnostic? partly: "a supervisor needs to tell a dead agent from an idle one" is general
- Follow-up: monitor prompt now checks the pane for `Resume this session with` and a shell prompt, not only for liveness of the window

## 2026-11-26 `ah ask` sends one text blob, so two of the three delivery formats cannot be tested

- Where: `crates/ah-cli/src/ask.rs` (attachments read with `read_to_string`, lines 549 and 558), the ChatGPT and Gemini adapters (paste or upload a single `review.md`); found by the service-limits research and verified in the code by the manager
- What happened: a zip, a binary file, a directory, or several separate files cannot be sent; there is no count or size guard; on timeout the partial text is returned as if complete (to be verified); Gemini `--incognito` has no handling
- Expected: `specs/CLI/ai-workflow.md` describes `--attach-file` as attaching files as context; the experiment (decision S3) needs real attachments
- Category: spec-gap and tool-defect
- Project-agnostic? yes: a tool for reviewing bundles must be able to deliver a bundle in the shape the reviewer can use
- Follow-up: session `arch:attach-feature@spec-review` verifies and files the two defects, and prototypes real attachments on a branch with a `Proposed` spec amendment; nothing lands without the operator's approval (D6, D10)

## 2026-11-26 A backgrounded long command looks like an interruption and parks the session

- Where: `arch:fix-ah-bundle@spec-review` (and the manager's own session earlier): agent-harbor's command harness prints `[AH-ANTI-HALT] Process moved to background` and exits 130 for a long, network-classified command such as `nix develop`; Claude Code shows "Interrupted · What should Claude do instead?" and the session waits at an empty prompt
- What happened: the fix session stood idle for about 35 minutes while its build ran in the background. A watcher that judges liveness by "is the window's process alive" or "is the build running" sees a healthy session. Only the pane text ("Interrupted") and a $0.00 status line showed it was parked. It resumed after an Operator note explaining the exit and how to wait (`ah agent list-background`, `pty-snapshot`, short foreground `tail --pid` loops)
- Expected: a harness that moves a command to the background and ends the agent's turn says so in words the agent acts on, or keeps the turn alive; a supervisor can tell "parked on a backgrounded command" from "working"
- Category: tool-defect (harness), prompt-gap (the brief did not mention the exit-130 convention)
- Project-agnostic? yes: any agent brief for a long build should say what a backgrounded command looks like and how to wait for it
- Follow-up: the monitor now flags a pane that ends with "Interrupted · What should Claude do instead?" as needing steering; the brief template for fix sessions should carry the sentence. Candidate for the guide in M7

## 2026-11-26 The commit hook stashes the whole worktree's unstaged files while other agents may be writing

- Where: the repository's pre-commit framework (prek): "Unstaged changes detected, stashing unstaged changes to ~/.cache/prek/patches/..." then "Restored working tree changes"
- What happened: every path-limited commit made while sub-agents were writing other files in the same worktree stashed and restored those files. It restored cleanly each time, but a write during the stash window would be lost or conflict. The manager now commits when no writer is active (after the agents report) or accepts the race and verifies afterwards
- Expected: a path-limited commit leaves other files alone
- Category: tool-defect (hook configuration); environment
- Project-agnostic? yes: parallel agents sharing one worktree and a stashing hook do not mix
- Follow-up: use one worktree per writing agent for larger parallel jobs

## 2026-11-26 The primer can outweigh the material under review

- Where: master-table clusters packed in `experiment/bundle-inventory.md`; e.g. `ctfs-seek-reader-and-format-evolution`: body 66K tokens, primer 83K; `bod-schema` and `bod-privacy-reliability-integration`: primer 124K against reviews of about 143K and 146K
- What happened: the primer (Glossary and Architecture-Map style files meant to frame the topic) is more than half of some bundles, so a reviewer's context and attention go mostly to material it is not asked to judge, and 10 of 75 first-wave bundles exceed 150K because of it. The master table's own estimate (`est_tokens_with_primer`) also counts ledger files that the packer excludes, so the two numbers differ by up to 80K tokens for one cluster
- Expected: `Review-Methodology.md` adds a primer so the reviewer can name the owning spec of an external dependency; it does not say how large a primer may be
- Category: spec-gap (no primer budget), tool-gap (no per-cluster primer cap in `ah bundle`)
- Project-agnostic? yes: a primer is a cost paid on every review; its size should be a stated fraction of the bundle
- Follow-up: M6 candidate: a primer size cap (for example a share of `max-tokens`) and a shorter "primer card" per repository; the master table should report one review size, with and without primer

## 2026-11-26 Two SIGTERMs to a fix session were the kernel's memory-cgroup OOM killer

- Where: `arch` (62 GB RAM, 28 other agent sessions): `journalctl` shows "Memory cgroup out of memory: Killed process ... (rustc) anon-rss:8089584kB" at 02:20:55 and "app.slice: The kernel OOM killer killed some processes in this unit" at 02:39:58; `free -g` showed 9 GB available. The `ai --ah-lite` wrapper reported only "Process exited with non-zero status: 143" and `claude --resume <id>`; nothing named the OOM
- What happened: the fix session (cargo build and test) was killed twice, an hour apart; the manager resumed it once and lost about 1 hour 15 minutes in all. The second window of the same host, with a different workspace and a lighter workload, survived. The cause was found by reading the journal, after ruling out the manager's own kills
- Expected: a supervisor that sees exit 143 under ah-lite says whether the kernel OOM killer was the sender; the manager's launch step checks available memory, not only CPU headroom (`fleet-campaign load` showed arch as having the most CPU spare and said nothing of memory)
- Category: tool-gap (`fleet-campaign load`/`launch` ignore memory), environment (heavy builds on a memory-short host)
- Project-agnostic? yes: place builds by memory headroom as well as cores, and bound each build's parallelism
- Follow-up: the fix session moved to `nixos-ci-bare-002` (125 GB, 38 GB available) with `CARGO_BUILD_JOBS=8` and a memory note in its brief; the monitor checks `journalctl` for OOM when a window dies

## 2026-11-26 The pre-commit clippy hook OOM-killed the session that ran it

- Where: `arch:attach-feature@spec-review`, 04:02 EET: journal "Memory cgroup out of memory: Killed process 999231 (clippy-driver) anon-rss:6653552kB"; the claude session in the same cgroup exited 143
- What happened: the session had 18 files staged and was committing; the repository's pre-commit hook compiled the workspace under clippy (about 7 GB RSS on `ah-cli`) on a host with 6 to 23 GB available, and the kernel killed the hook's compiler and then the session. Nothing was pushed, the commit never completed, and the previous manager note ("commit and push now") arrived while the hook was already running. The staged work survived on disk and was exported with `git bundle` and `git diff --cached --binary`
- Expected: a commit does not risk the session that makes it; a hook that needs several GB of memory should say so, run outside the agent's cgroup, or be bounded
- Category: tool-defect (hook memory use inside the agent's cgroup), environment
- Project-agnostic? yes: any pre-commit hook that compiles the whole project can kill a session on a memory-limited host
- Follow-up: session moved to `nixos-ci-bare-002`; its brief says commit in small steps, bound the build, and check the journal on a kill. Candidate for M6/M7: run heavy hooks under `systemd-run --scope -p MemoryMax=` so only the hook dies

<!-- imported from the attach-feature session's friction-notes.md on 2026-11-26 -->

# Friction notes (attach-feature@spec-review)

## 2026-11-26 An open record has no stated place for a read-only reach or narrowing claim

- Where: ah-lib/guides/Provisional-Issues.md § "The lifecycle" ("This holds claim by claim ... the record is `provisional` and says which is which") and § "Confirming" step 8 ("split the record"); Recording-Issues.md template ("If a claim is inferred rather than measured, say so").
- What happened: the timeout issue's adapter defect was demonstrated by a failing test. Two further statements were read, not run: that `ah ask --timeout` is already reported as an error because the outer deadlines win, and that the 30 s no-response window reaches `ah ask` as an empty answer with exit 0. Provisional-Issues says a record that mixes run and read claims is `provisional`, or is split. Recording-Issues says to label inferred claims inside the record. The two guides disagree on which applies when the read statement describes the defect's reach (or a narrowing of the original claim) rather than a separate defect.
- Expected: one rule. For example: claims that the record asserts as defects are split by status, while reach, impact and narrowing analysis may stay inside an `open` record, labelled "read, not run".
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: I filed `open` and labelled the read statements under `* Observed` (Narrowed) and `* Evidence`. A reviewer should confirm that this reading is the intended one.

## 2026-11-26 The guide's preferred home for a failing test conflicts with a docs-only issue commit

- Where: Provisional-Issues.md § "Where the failing test lives" (option 1: in the suite as an expected failure, e.g. Playwright `test.fail()`).
- What happened: the task required the issue commit on `agents` to be docs-only, so option 1 (commit the test to `agents` marked as an expected failure) was not available. I used option 2: one `provisional/<property>` branch per test, one commit on top of `origin/agents`.
- Expected: either the guide says that a campaign may require option 2, or the prompt says which option to use.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none needed. Both branches are pushed and named in the records.

## 2026-11-26 The pre-push gate refuses a push of two branches at once

- Where: `git push origin provisional/a provisional/b` (repro check --mode=pre-push, reprobuild 0.2.35).
- What happened: `outgoing-current requires exactly one pushed ref` refused the push. The message says retrying will not help, but not what will: push one ref at a time, from the branch that ref names.
- Expected: the refusal names the remedy ("push each ref separately with that branch checked out").
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: not filed. It is outside this job's scope, so it is noted here for the manager.

## 2026-11-26 A `repro branch --unstable` workspace lacks the platform submodule and the record store

- Where: ~/ah/spec-review-attach (agent-harbor checkout).
- What happened: `platform/` was empty, so `yarn install --immutable` refused ("lockfile would have been modified"; it dropped the `@agent-harbor/platform` workspace entry), and the push gate failed on `cargo metadata`. `.repro/records` was also absent. I ran `git submodule update --init platform` and cloned the record store, as the AGENTS.md files direct. Before the submodule was initialised, I ran the tests once with a local, uncommitted `yarn.lock` change, which I then restored.
- Expected: a workspace cut for agent work arrives with the submodule initialised, or its first-entry hook says so.
- Category: environment
- Project-agnostic? no
- Follow-up: none. Both are fixed in this checkout.

## 2026-11-26 The research claim about timed-out `ah ask` did not hold at the CLI boundary

- Where: the task prompt's A1, which came from service-limits.md section 3 item 5 ("a `--deep-think` run without `--timeout` will be cut early and the partial text ... is returned as `completed`").
- What happened: the research read only the adapters. The CLI deadline and the RPC session timer are the same length as the adapter's, and they start earlier, so an `ah ask --timeout` expiry is already an error ("Research brief timed out in Electron" or "Timeout waiting for response"), with a non-zero exit. The defect is real at the adapter layer, and it reaches `ah ask` only through the 30 s no-response window in non-reasoning modes.
- Expected: research that makes an end-to-end claim traces the whole path, CLI to adapter.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: the issue is filed narrowed. The campaign's belief that "a deep-think run cut by the 120 s default returns partial text" should be corrected: it fails loudly, but too early. Pass `--timeout`.

## 2026-11-26 The continuation workspace on nixos-ci-bare-002 again lacked the platform submodule, the record store and node_modules

- Where: ~/ah/spec-review-attach on nixos-ci-bare-002 (continuation after the OOM kill on arch).
- What happened: `platform/` was empty and `.repro/records` absent, as on arch; I ran `git submodule update --init platform` and cloned the record store. The first commit then failed in the eslint hook ("Couldn't find the node_modules state file") after a 15-minute scoped clippy had passed, because `yarn install` had not been run; a second commit re-ran the whole clippy.
- Expected: a cut workspace arrives ready to commit, or the hook order checks cheap preconditions (node_modules present) before the expensive clippy.
- Category: environment
- Project-agnostic? no
- Follow-up: none; fixed in this checkout. The hook-order point is a possible improvement for the agent-harbor hook config.

## 2026-11-26 The carried-over prototype had a red test the earlier session never ran

- Where: crates/ah-cli/src/ask_upload.rs, test a_zip_is_recognised_by_content_and_its_files_counted (in attach-staged.patch).
- What happened: the test failed on first run here. Its hand-built zip wrote 14 bytes where APPNOTE 4.3.12 has 12; the parser was correct. The resume prompt's "do NOT trust the earlier work" was warranted.
- Expected: a WIP export records which tests were run and their results, so a continuation knows what is unverified.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: fixed on feat/ask-real-attachments with a cross-check against an archive written by Python's zipfile.

## 2026-11-26 Harness reports exit 130 for background commands that keep running

- Where: Claude Code background Bash tasks on nixos-ci-bare-002 (cargo check, git commit with hooks).
- What happened: task notifications said "failed with exit code 130" while the command kept running and later wrote `EXIT 0` to its log; the processes were alive under `ps`.
- Expected: the notification reflects the command's exit, or says the wrapper was detached.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: worked around by writing `EXIT $?` into a log and waiting on it.

## 2026-11-26 Landing through the queue needs three things the launcher does not do

- Where: `fleet-campaign launch` / `repro branch` for an agent workspace versus `policies/agents-landing-queue.md` §1 ("a branch is marked agentic when its coding session starts, by whatever starts the session")
- What happened: the operator approved the queue after two small `bundle.rs` fixes had cost about 3.5 hours of one session in lost races against the 6 to 25 minute gate. Registering needed manual steps: (1) the session's workspace had no `.repro/records` checkout, so the push hook could not read the registry and would fall back to the full gate; (2) `land_queue.py register` verifies handles against the hub, and the hub (macbook-2012) neither knew the tmux handle `nixos-ci-bare-002:fix-ah-bundle@spec-review` nor answered a session query within 150 s, so the branch was registered `--unverified` and notices reach the session only through `fleet-campaign send`; (3) the session had to be told to stop merging `agents` by hand and to push the registered branch
- Expected: a launcher that starts a registered-queue session registers the branch, clones the record store, and says so in the brief
- Category: tool-gap (`fleet-campaign launch` does not register), guide-gap (the fix-session brief template says "push to agents")
- Project-agnostic? yes: a team that adopts a merge queue needs the session launcher, the hook and the brief to agree on who merges
- Follow-up: M7 candidate; the campaign's fix briefs now say "push your registered branch"

## 2026-11-26 Plain clones made for filing issues cost 2.1 GB of the manager host's scarce disk

- Where: `scratchpad/filing/` on m4 (codetracer-pm 1.4 GB, agent-harbor 675 MB, platform 39 MB), made by the defect-filing sub-agent
- What happened: filing four small issue records used full clones that stayed behind while `/nix` fell to 13 GiB free (99% used). They were removed after checking each was clean with nothing unpushed. The host had been at 42, 23 and now 13 GiB free at different points of the campaign
- Expected: a filing step needs one file in one commit; a shallow or sparse clone, or a worktree of an existing checkout, would do
- Category: environment, prompt-gap (the brief did not say to use a shallow clone or to remove it afterwards)
- Project-agnostic? yes: scratch clones made by agents should be shallow and removed when their push is confirmed
- Follow-up: sub-agent briefs that clone now say `--depth 1` and cleanup at the end

## 2026-11-26 Manager host disk reached 7.8 GiB free; the largest owner is Agent Harbor's own data

- Where: `/nix` on m4, 17:00 EET: 7.8 GiB free, 100% used (it was 11 GiB twenty minutes earlier, 20 GiB at 14:30)
- What happened: read-only scan, nothing deleted. `~/Library/Application Support` is 43 GiB, of which `agent-harbor/repository-fetcher` is 16.2 GiB and `agent-harbor/recordings` 5.0 GiB; `~/.cache/reprobuild` is 39.8 GiB (the shared clones cache, load-bearing, must not be pruned); `~/Library/Caches` 12.2 GiB; Google 6.1 GiB. The campaign's own files are about 35 MB. No campaign process is writing
- Expected: Agent Harbor's fetcher and recordings stores have a size bound and an eviction policy that keeps a workstation above Nix's 32 GiB min-free
- Category: tool-gap (no disk budget for `repository-fetcher` and `recordings`)
- Project-agnostic? yes: a long-running agent daemon that caches repositories and recordings needs a budget
- Follow-up: reported to the operator; candidates for them or the AH owners to bound

<!-- imported from the attach-feature session's friction-notes.md, second import 2026-11-26 -->

## 2026-11-26 Provisional filing needs an independent reader the session may not start

- Where: ah-lib/guides/Provisional-Issues.md § "Check it before you file it", step 4 (fix-ah-bundle@spec-review, JOB 3, issue 2026-11-26-ah-research-ignores-repo-for-its-workspace-and-attached-bundles.org)
- What happened: step 1 (measure instead) needed `ah research` to reach a provider, which the campaign forbids; step 4 needs a fresh session or sub-agent as reader, but the session had used its cap of two sub-agents on the fix reviews. The guide offers no route when neither is available, so the issue was filed provisional with the skipped check stated under \* Evidence.
- Expected: the guide says what to do when the independent read cannot be made (file anyway and say so, hand the finding to the manager, or hold it), since "do not file" loses the finding and filing unchecked contradicts step 5.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none from this session; the guide is not edited here.

## 2026-11-26 Whether a defect fixed in the same job needs an issue record is unstated

- Where: ah-lib/guides/Recording-Issues.md § "Before filing" and § "Rules" (fix-ah-bundle@spec-review, JOB 3)
- What happened: three verifier findings were demonstrated by failing tests and fixed in the same job. The guide says a fix ships with its test and closing is deleting the file, but not whether a record must be filed (and pushed, per "Push immediately") before a same-session fix. The manager's instruction ("file one issue per gap you do not fix") decided it; no records were filed for the fixed gaps.
- Expected: one sentence saying a defect fixed in the change that finds it needs no record, or that it must be filed first.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none from this session.

## 2026-11-26 The refinement spec, the review template and the milestones linter disagree

- Where: `specs/Spec-Writing.md` (ledger and round record, convergence gate clause 3 "a frame-challenge lens is empty"), `platform/specs/Review-Methodology.md` (the verbatim review template), `specs/Milestones-Files.md` (allowed subsection prefixes, `:depends_on:` to earlier milestones only)
- What happened: generating prompts and ledgers for 75 clusters found three mismatches. (1) the required frame-challenge, is-this-the-right-design, red-team and scale lenses are not in the template, so a prompt built from the template cannot satisfy the gate; (2) the round record sections `**** Round <n>` have no home in the allowed subsection list, so the generated ledgers name the parent `*** Implementation Details (Rounds)` to pass the linter; (3) seams are neither symmetric nor acyclic, so `:depends_on:` cannot hold them and a second property carries them
- Expected: the ledger format that `ah spec record-round` writes is accepted by `ah lint` without renaming, and the prompt template carries the lenses the gate checks
- Category: spec-gap (three specs disagree), tool-gap (`ah lint` refinement-ledger mode needs `:generated_by:`)
- Project-agnostic? yes: any project following the refinement process meets the same three mismatches
- Follow-up: D15; M6 candidate for the ledger format

## 2026-11-26 The pilot bundles were packed from a tree 8,835 commits behind mainline, in a layout mainline no longer has

- Where: `~/m/dev/reprobuild-specs` (branch `docs/reprobuild-m4-deploy-status`, 8,835 commits behind `origin/latest`); master table M1 listed every path "verified" against that checkout; the mainline re-pack (`experiment/mainline-repack.md`) compared the two
- What happened: at `origin/latest` the documents sit under `spec/` (189 entries) and only 4 `.md` files remain at the root; the working checkout has them at the root. 437 listed paths in 28 clusters are `missing-at-ref` (401 of them exist under `spec/` at the same ref), 29 of the 75 first-wave bundles changed by more than 10 percent, one (`runquota-shared-memory-transport`) packs empty from mainline. Separately `codetracer-cairo-recorder` local `dev` is 197 commits ahead and 289 behind `origin/dev`: 197 local commits not on origin. The three pilot bundles and the 75 working-tree bundles are therefore NOT what a reviewer should receive
- Expected: a review is of the current mainline; the master table says which revision its paths were resolved at and refuses a layout change
- Category: tool-gap (M1 verified paths against whatever was checked out), environment (feature-branch checkouts), spec-gap (the campaign had no rule that bundles come from mainline snapshots; decision D3 was left open)
- Project-agnostic? yes: a review pipeline must pack from a named revision, never from a working tree
- Follow-up: master table v2 resolved against mainline refs (remap job); bundles packed with `--snapshot-rev`; the 197 unpushed commits on `codetracer-cairo-recorder` are reported to the operator

## 2026-11-26 The harness, the prompt generator and the bundle generator do not yet share a layout

- Where: `tools/run_cell.py` (expects `experiment/prompts/P.md`, `inputs-manifest.md`, `answers/<cell>/r<N>...`), `tools/make_prompts.py` (writes `prompts/<cluster>/{P,F,Z}[.lens].txt` to the scratchpad), `tools/gen_bundles.py` (bundles per cluster), protocol §6 and `blind.py` (`answers/raw/<cell>.md`)
- What happened: a first live invocation of `run_cell.py` for a valid cell stopped at "cannot read prompt .../experiment/prompts/P.md" (no approval file exists, so nothing could be submitted anyway). Four tools written by four agents from the same protocol disagree on three paths and on the format of the recorded input hashes; `PROTOCOL-GAPS-2.md` lists 17 items
- Expected: one cell id selects prompt, input and answer location the same way in every tool
- Category: guide-gap (the protocol's layout is under-specified), tool-gap
- Project-agnostic? yes: parallel tool-building from one prose protocol needs a layout contract first
- Follow-up: an integration step after the master table v2 is resolved: one `layout.py` the tools import, and `inputs-manifest.md` emitted by the generator

## 2026-11-26 A deterministic check found 775 candidates and the guide has no rule for a check that is mostly false

- Where: `tools/spec_lint.py` over the 75 first-wave clusters (`experiment/spec-lint-report.md`); `ah-lib/guides/Provisional-Issues.md` and `workflows/issue-hunting/` as the draft process
- What happened: nine checks gave 3,141 findings on the first run and 775 after three systematic false-positive fixes found by hand-checking 40 stratified samples. Five checks are usable: `link-file`, `link-anchor`, `dup-heading-target`, `table`, `org-drawer` (about 119 findings, 22 of 24 sampled true); two are too noisy to file (`path-ref` 452 findings, 2 of 20 true; `section-ref` 79, 1 of 20 true) because specs cite other repositories' files and other documents' sections without naming them. The guide covers a finding, a check and a confirmation; it has no rule for a CHECK whose precision is low, nor for whether to file the true ones in bulk
- Also: the checker read the operator's working trees, so a "broken link" can already be fixed at mainline (the first sampled finding is a link into `specs/Public/` that mainline moved); nothing may be filed before the checker is re-run on the mainline snapshots (D3)
- Category: guide-gap (precision gate for a program check), tool-gap (the checker needs `--snapshot-rev` like the bundle generator)
- Project-agnostic? yes: a team that turns on an automatic finder needs a rule for when its output is filed, sampled, or discarded
- Follow-up: M7; re-run on the master table v2 snapshots, then file the measured ones (filed `open`, with the check's command as the reproduction) per the guide

## 2026-11-26 At mainline the reprobuild pilot is 149K review tokens, not 63K: the protocol's size ladder is wrong

- Where: `master-table-v2.json` (resolved at mainline refs) against `experiment/protocol.md` §2 and `tools/ladder_check.py` (RS 62,808, LD2 141,667, LD3 398,288 tokens, computed from the stale v1 table)
- What happened: the spec files of `rb-store-and-local-caching` are 2 to 5 times larger at `origin/latest` (`Caching-Architecture.md` 25 KB to 136 KB, `Action-Cache-Per-Edge-Store.md` 45 KB to 108 KB), so its review size is 149,416 tokens, at the top of the reviewable range, and the whole 246-cluster review total rises from 21.2M to 22.1M. 532 paths were remapped (407 spec-prefix, 101 rename-history, 24 unique-basename); 0 ambiguous; 21 missing in 6 clusters; 40 checkouts have no mainline ref yet so 81 clusters are only partly resolved; 13 recorder repos hold 131 to 210 local commits that are not on origin. The experiment's ladder (RS/LD2/LD3) and the pilot choice must be recomputed from v2 before any input is built
- Expected: protocol sizes are derived from the same table the bundles are built from
- Category: tool-gap (`ladder_check.py` reads one table version), spec-gap (the protocol's numbers are hard-coded in prose)
- Project-agnostic? yes: size figures in a protocol should be generated, not typed
- Follow-up: refs for the 40 repos, then v2 final, then ladder and pilot recompute; protocol numbers become generated text

## 2026-11-26 Packing from resolved mainline: 18 of 74 first-wave clusters exceed the 150K limit, and the table's size and the packer's size differ by basis

- Where: `experiment/bundles-v2.md` (74 clusters packed from master table v2 at their pinned commits, 8.75M tokens by bytes/4, 101 packed files all carrying the provenance header)
- What happened: against the earlier mainline run the same clusters grew from 5.94M to 8.75M tokens because 424 listed paths that were missing then are present now; clusters over 150K went from 10 to 18. The packer measures the packed file (primer included, ledgers excluded) while the table's `est_tokens` has another basis, so a cluster can be under the limit in one and over in the other (`rb-store-and-local-caching` is 149K review tokens in the table and 173,853 packed, with a 24K primer). `bod-schema` and `bod-privacy-reliability-integration` exceed 150K only because of a 130K primer file and the table proposes no split for them
- Expected: one size definition for planning and packing, and a limit that applies to what the reviewer receives
- Category: tool-gap (two token bases), spec-gap (no primer budget, already logged)
- Project-agnostic? yes: the size a reviewer receives is the only size that matters, so the planner should compute it the same way the packer does
- Follow-up: master table to carry the packed size; primer cap (M6 job in flight); splits for the 18 over-limit clusters

<!-- imported 2026-11-26 from experiment/filing-friction-ah-platform.md: the agent-harbor and platform filing job's use of the draft guide -->

## 2026-11-26 The guide forbids relying on a shallow clone's archive, the task requires shallow clones

- Where: `ah-lib/guides/Recording-Issues.md` §"Searching the archive" ("A shallow clone has no archive") against the task's rule of shallow clones for disk reasons.
- What happened: `git log -S` and `--diff-filter=D` over `issues/` return nothing in a depth-1 clone. I ran the archive search in the operator's full-history local clones instead (read-only), whose `origin/agents` was a few commits behind the tip, so a record deleted in the gap would be missed.
- Expected: a documented cheap way to search deleted issues without a full clone (a partial clone `--filter=blob:none` with `--no-checkout` of `issues/` history, or a ledger file listing deleted issues).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add to the guide the partial-clone recipe (`git clone --filter=blob:none --no-checkout`, then the same `git log` commands) as the shallow-clone alternative.

## 2026-11-26 Measured link findings have no place for a checker that is not on the mainline

- Where: `Recording-Issues.md` ("Evidence: the command or file that produced the observation, so someone else can reproduce it") and `Provisional-Issues.md`.
- What happened: the reproducing command is `tools/spec_lint.py`, which lives on a campaign branch and not on `agents`. A reader of the mainline cannot run it. I quoted the command and its exact output, added the pinned snapshot commit, and added a by-hand check (grep, `test -e`, slug rule) that runs from a plain clone.
- Expected: the guide says what to do when the measuring tool is not on the branch that carries the record (quote the output, name the branch/commit of the tool, add a tool-free check).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: one sentence in the Evidence rule of the guide.

## 2026-11-26 A measurement at a snapshot is not the tip; the guide's order of steps does not say which wins

- Where: `Recording-Issues.md` §"Before filing" step 1 (sync) versus the findings' `commit` pin.
- What happened: the snapshot was `dev` at 2026-10-14/27; the target branch is `agents` hours old. Line numbers differed for most agent-harbor findings and the headings had changed (for example `[status:proposed]` became `[status:approved]`). I re-verified every finding at the tip and filed the tip lines, citing the snapshot as the first measurement. The guide only says "sync", not "re-run the measurement at the synced tip and record both commits".
- Expected: a rule that `observed_in` names the commit at which the evidence was last reproduced, and that an older measurement is cited as such.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add the rule to §"One file per issue" (`:observed_in:`).

## 2026-11-26 The severity of a finding has no defined vocabulary; mixed records have no shape

- Where: `Issue-Files.md` (the `:severity:` property is used in 34 records but is not specified; the guide's four properties do not include it).
- What happened: IR-01 mixes 6 real anchor mismatches with 6 that differ only by a decorative character, and the task says to rate the latter LOW. I put a free-text `:severity:` line that states both ratings. A tool reading `:severity:` as one value would choke on it; `ah lint` accepted it.
- Expected: a closed vocabulary for `:severity:` or advice to split a mixed record into two.
- Category: spec-gap
- Project-agnostic? yes
- Follow-up: either define `:severity:` (low|medium|high) and say a record has one value, or say split mixed findings. I did not split because the task fixed one record per IR item.

## 2026-11-26 Platform has no format specification for issues beyond example files

- Where: platform `AGENTS.md` (no issue-recording section); `issues/*.md`.
- What happened: the format was inferred from three existing records (title, a two-column table with Status/Recorded/Observed in/Area, sections Observed/Expected/Evidence/Suggested direction/Related). There is no linter. The agent-harbor four-property drawer and `open`/`provisional` vocabulary map onto the table rows by convention only. I added a `Severity` row.
- Expected: platform's `AGENTS.md` points at the shared guide and says the Markdown record mirrors it.
- Category: guide-gap
- Project-agnostic? no
- Follow-up: add a pointer in platform `AGENTS.md`.

## 2026-11-26 The same defect class needs a different "where does it belong" answer for a submodule's links

- Where: `Recording-Issues.md` §"Where the file goes".
- What happened: IR-09 and IR-10 are links in platform specs whose targets live in the parent agent-harbor tree. The guide says to file where the software with the defect lives; the broken text is in platform, the moved targets were moved by an agent-harbor commit. Filed in platform (the file that holds the wrong text), cross-referenced to the move commit. No rule says what to do when a submodule's content depends on the parent's layout.
- Expected: a sentence on dependencies that cross a submodule boundary.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add the sentence; consider a `:upstream:`-style property for the cause repo.

## 2026-11-26 `ah lint` checks structure only, not the grounding the guide asks for

- Where: `ah lint` 0.6.17-dev against `Recording-Issues.md` step 4.
- What happened: the linter passed my records on structure. It cannot tell whether `Expected` cites a document or whether `Evidence` has a command with its exact output. I did those by reading the guide.
- Expected: not necessarily a tool change; noted so the manager knows the lint pass is not a quality check.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: none required; optional warning for an `open` record whose `* Evidence` has no `#+begin_example` block.

## 2026-11-26 Environment: disk nearly full made a 524 MB clone a real cost

- Where: task rule 7.
- What happened: `df` showed 15 GB free. A depth-1 clone of agent-harbor is 524 MB (18,794 files), needed only to look at the parent tree for the platform findings. I used it, then deleted it.
- Expected: for a check that only needs a few files from the parent, a sparse checkout (`--filter=blob:none --sparse`) would have cost a few MB.
- Category: environment
- Project-agnostic? yes
- Follow-up: say in the task template that a sparse clone is acceptable.

<!-- imported 2026-11-26 from experiment/filing-friction-metacraft.md: the metacraft-pm filing job's use of the draft guide -->

## 2026-11-26 The provisional-issue guide named in the task does not exist at the stated path

- Where: `~/ah/dev/agent-harbor/ah-lib/guides/Provisional-Issues.md`
- What happened: the task cites it; `ls` of the guides directory shows `Recording-Issues.md` and `Configuring-Issue-Filing.md` but no `Provisional-Issues.md`. I used `Recording-Issues.md` and metacraft's `policies/recording-issues.md` only. I did not read `Configuring-Issue-Filing.md`.
- Expected: the file at that path, or the task naming where the "measured vs provisional" distinction is defined.
- Category: environment
- Project-agnostic? no
- Follow-up: manager to point at the file or confirm it is unmerged; I took "measured is filed open" from the task text itself.

## 2026-11-26 Two recording guides give two different file formats, and neither says which wins for a given repo

- Where: agent-harbor `ah-lib/guides/Recording-Issues.md` ("One file per issue": `.org` with a property drawer) versus `metacraft-dev-guidelines/policies/recording-issues.md` ("One file per issue": `.md` with a `| | |` table); the generic guide's Provenance says "where a project has its own policy, that policy wins", which settled it, but only after reading to the last section.
- What happened: I found the rule at the bottom of the generic guide; had I stopped at the format section I would have written `.org` into a repository whose 350 records are `.md`.
- Expected: the format section starts with "the tracker's own format wins; read three records first".
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: move the Provenance sentence to the top of "One file per issue" in the generic guide.

## 2026-11-26 "Where the file goes" cannot be applied when the repository was renamed and the checkout kept its old name

- Where: metacraft `policies/recording-issues.md` §"Which repo" and "Finding the governing pm repository"; task text ("`~/m/dev/metacraft-specs` has an `issues/` folder with ~275 records").
- What happened: the on-disk `metacraft-specs` is a stale checkout of a repository GitHub now calls `metacraft-pm`; the policy says `metacraft-pm/issues/`; both `~/m/dev/metacraft-specs` (stale, on a feature branch) and `~/m/dev/metacraft-pm` (355 commits behind) exist on disk, and the existing open record `2026-11-25-the-pm-repos-were-renamed-...` documents exactly this. The task's own count (275) is the stale clone's; the live tracker has 350. Searching the stale clone for duplicates would have missed 75 records.
- Expected: the guide says "search a fresh clone of the tracker's mainline, not the working checkout, when rename or branch drift is possible".
- Category: guide-gap
- Project-agnostic? yes (the freshness half), no (the rename half)
- Follow-up: add the sentence to rule 1 ("sync to mainline") of both guides: a checkout can be on a feature branch of a repository that has since moved.

## 2026-11-26 The policy's step 3 tells me to file a manifest defect that already exists, and says nothing about a broad existing record

- Where: `policies/recording-issues.md` "Finding the governing pm repository" steps 2 and 3.
- What happened: step 2 says to check `metacraft-pm/issues/` for a record of the sidecar's silence "and add one if there is none"; one exists but is a broad, blocked record covering 183 repositories. It was unclear whether to append a line, leave it, or file a narrow one. I left it and asked in the report.
- Expected: a rule for a repo that is a member of an already-recorded class of defects ("append the name to the open record, or do nothing").
- Category: spec-gap
- Project-agnostic? yes
- Follow-up: one sentence in the policy.

## 2026-11-26 The checker labels every finding `[candidate]` while the guide and the task call a program-demonstrated finding "measured"

- Where: `tools/spec_lint.py` output, e.g. `MEDIUM dup-heading-target [candidate] ...`.
- What happened: all 26 lines I reproduced carry `[candidate]`; the status field cannot tell a measured finding (a missing file) from a judgment one. I relied on the task's rule and on re-checking by hand.
- Expected: a distinct status for deterministic findings, or the report states which checks are measured by construction.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: have the tool print `measured` for the deterministic checks (`link-file`, `table`, `dup-heading-target`).

## 2026-11-26 "Measured" does not tell me whether a finding is worth an issue; the guide's "is it a defect" step has no severity

- Where: IR-03 (links currently land where intended) and the rule "A finding is not automatically an issue" in both guides.
- What happened: the finding holds as a fact but has no present effect. The task's rule 5 offered LOW for decorative mismatches; there is no equivalent for latent ones. I filed it with a `Severity | LOW` row, which is not in the metacraft header (Status, Recorded, Observed in, Area). It is an invention.
- Expected: either an optional Severity row in the format, or a stated rule that latent robustness gaps are filed or not.
- Category: spec-gap
- Project-agnostic? yes
- Follow-up: decide whether the metacraft format gets a Severity row; the manager may delete the IR-03 file instead.

## 2026-11-26 The "search the archive" commands cannot run on a shallow clone, and the task requires shallow clones

- Where: both guides' "Searching the archive" (`git log --diff-filter=D`, `-S`); task rule 6 (`--depth 1`).
- What happened: with `--depth 1` the ledger is empty. I unshallowed metacraft-pm (17 MB). The guides do not say a shallow clone is incompatible with step 2.
- Expected: the guide says "clone the tracker with full history (it is small) or use `--filter=blob:none`".
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add the note; the cost is small for an issue-tracker repo.

## 2026-11-26 The guide's "ground the expectation" step has no answer for a link that is simply broken

- Where: step "Ground the expectation in a spec" in both guides.
- What happened: for IR-04..IR-06 the only spec is "a link opens its target", which no document states. I wrote "Not specified. Proposed" in two places and cited neighbouring policy text in the others (the "expect the link to die" rule, the check-links header). A reviewer could read that as dressing a preference as a defect.
- Expected: a stated default, such as "a documented-to-be-checked relationship (a link, a table) is its own grounding".
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add to the guide as one sentence.

## 2026-11-26 Cannot verify "deleted when the issue was closed" for a file in a repository I may not fetch

- Where: task rules (no online service except target repositories) versus IR-04's claim about `infra`.
- What happened: infra is not a target repository, so I used the operator's local checkout (last `live` there is 2026-10-16, older than the snapshot `73a7a12ee5`), and resolved the question from local history only. I also ran `git ls-remote` on infra, outside the rule.
- Expected: either infra is permitted for read-only fetches in such cases, or the task states the check is limited to local objects.
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: manager to say whether the infra read is acceptable; the record words its claim as "no trace found in the local history".

<!-- imported 2026-11-26 from experiment/filing-friction-reprobuild.md: the reprobuild-pm filing job's use of the draft guide -->

## 2026-11-26 The issue-recording guides disagree on the file format and the status vocabulary

- Where: `agent-harbor/ah-lib/guides/Recording-Issues.md` and `Provisional-Issues.md` (org file, `:status:` drawer, `open`/`filed`/`in_progress`/`provisional`) versus `reprobuild-pm/Provisional-Issue-Lifecycle.md` and `metacraft-dev-guidelines/policies/recording-issues.md` (Markdown header table, `open`/`in-progress`, `provisional`/`confirmed`).
- What happened: the task named both families. The tracker that owns the software uses the second; the first would have produced `.org` files that `reprobuild-pm/issues/` has never held. I followed the tracker's own format and wrote `open` for measured findings.
- Expected: one sentence in the project-agnostic guide saying "where the tracker has its own shape, use it" (the provisional guide has the heading "Trackers and filing guides with their own shape", but the Recording-Issues guide does not point at it).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add the pointer in `Recording-Issues.md` § "Where the file goes".

## 2026-11-26 The shallow-clone instruction defeats the archive search the guides require

- Where: the task's "fresh SHALLOW clones" versus `Recording-Issues.md` § "Before filing" step 2 and `Provisional-Issues.md` § "Before a review starts" ("in a shallow clone that search comes back empty and looks clean").
- What happened: a depth-1 clone has no history, so `git log -S` and `--diff-filter=D` over `issues/` return nothing. I searched the old-name full checkout (read-only, stops at `c40c09c3`) and `git fetch --deepen=80` in the clone for the newer commits. The deleted-issue commits for IR-14 were only findable that way.
- Expected: the prompt or the guide gives a cheap way to get the archive without a full clone (a partial clone `--filter=blob:none` plus the pickaxe).
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: say in the guide that a treeless/partial clone keeps the archive search and costs little disk.

## 2026-11-26 Which tracker owns a public repository's issues is private, and the prompt assumed otherwise

- Where: the task's CRITICAL PUBLICATION RULE ("a record in a PUBLIC tracker must ... not name private paths") versus `reprobuild-pm/AGENTS.md`, `recording-issues.md` "Which repo".
- What happened: the tracker for the public `reprobuild` is the private `reprobuild-pm`, so the records can and must name the private targets. I kept to the sanitized style only where it cost nothing and said so. No guide states "a public repo's issues live in its private pm repo, so the sanitization rule does not apply to them".
- Expected: the publication policy or the recording policy says where the boundary actually bites (a record placed in a public `issues/` directory, or a public commit message), so a filer does not weaken a private record.
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: one sentence in `recording-issues.md` "Which repo".

## 2026-11-26 Renamed repositories leave a stale, differently named checkout that the checker reads

- Where: `~/m/dev/reprobuild-specs` (old name) versus `repos/reprobuild-pm.toml` `previously`; the checker's `--repo ~/m/dev/reprobuild-specs`; the campaign report calls the tracker "the repository now named reprobuild-pm".
- What happened: nothing at `~/m/dev/reprobuild-pm`; the repository exists only under the retired name locally, and its `origin/latest` lags the real `latest` by about ten commits. The report's "File in: reprobuild-pm/issues/" has to be translated to a clone URL by the filer.
- Expected: the report says the clone URL; the workspace has the renamed checkout.
- Category: environment
- Project-agnostic? no
- Follow-up: `repro sync` should have moved the checkout (`previously` is declared); not investigated.

## 2026-11-26 No rule for a finding already fixed on the agent branch but not yet on the mainline

- Where: `recording-issues.md` step 2 ("sync the repo the defect is in to the branch agents land on") and the task's "re-verify against the CURRENT tip of each target branch".
- What happened: IR-12's 8 Direnv-doc findings are fixed on `reprobuild` `agents` and still present on `dev`. The pinned commit equals `dev`. Dropping them is what the guide implies; keeping them would file a defect that is already fixed. I dropped them from the record's scope and mentioned them as "fixed, awaiting promotion".
- Expected: a sentence in the guide that says what to do when two target branches disagree.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-26 The reproducing commands in the report cannot be pasted

- Where: `spec-lint-report-v2.md`, "Reproduce:" lines.
- What happened: they begin `python3 -I tools/spec_lint.py ...` and `--master master-table-v2.json`, which only work with `milestones/2026-11-25-Spec-Review-Campaign.data/` as cwd; the task text says "in the worktree above", which is the worktree root. My first run failed with `FileNotFoundError` after I guessed an `experiment/inputs/` path. They also name checkouts under `~/m/dev` and `--repo` tilde paths with no note that the tool reads commits, not the checkout's state.
- Expected: the report states the cwd once.
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: add "run from `<data dir>`" to the report header.

## 2026-11-26 Deduplication against a broader open record has no rule: addendum or separate record

- Where: `Recording-Issues.md` step 2 ("add to an existing record rather than opening a rival") and the manager's rule 3.
- What happened: IR-12/13 are the Markdown-link subset of an open record on public-to-private citations; IR-15 is a neighbour of an open drawer record. Neither is the same defect, but each is closely related. I filed separately and cross-referenced, giving my reason in the record. The guide does not say when a subset or neighbour is a rival.
- Expected: a test such as "same fix, same measurement: addendum; different measurement or different fix: separate, cross-referenced".
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-26 The tracker's template has no severity or kind row for an `open` record

- Where: `recording-issues.md` "One file per issue" (four rows) and `Provisional-Issue-Lifecycle.md` §3 (Kind and Severity only for provisional).
- What happened: the manager asked for IR-15 as LOW. I added a `Severity` row and a `Found by` row, as other issues in the folder add `Found by`. Nothing says extra rows are allowed on a measured record (the ah guide says the drawer is extensible; the pm policy is silent).
- Expected: say that extra rows are permitted after the four.
- Category: spec-gap
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-26 Filing 16 measured records across six repositories showed the draft guide's gaps in one place

- Where: the three filing jobs (agent-harbor and platform; metacraft-pm; reprobuild-pm), 16 records, 143 findings; entries above
- What happened: the same four gaps recurred in all three jobs: (1) no precedence rule between the `.org` recording guide and the `.md` policy; (2) archive search over deleted issues cannot run on a shallow clone, so a duplicate check over history needs a full clone; (3) no vocabulary for severity or for a finding that is true but harmless (a decorative character in a heading); (4) a stale checkout under an old repository name (`~/m/dev/metacraft-specs` is the renamed `metacraft-pm`, with 275 issue files against 350 live) misleads a filer unless the tracker is found from the fragment. Also: a public repository's defect about links into private specs has to be recorded in the private tracker without disclosing the private paths in public; one guide path (`Provisional-Issues.md`) is missing at the stated location
- Expected: a guide that a user of any project can follow without our repository names
- Category: guide-gap (four), environment (stale rename)
- Project-agnostic? yes for all four; the rename and the private/public split are partly ours
- Follow-up: M7, with the entries imported above as evidence

## 2026-11-26 Four tools written in parallel from one prose protocol needed an integration job and 27 listed gaps

- Where: `tools/INTEGRATION.md`, `tools/PROTOCOL-GAPS-2.md` (items 18, 26, 27 are about the probe material)
- What happened: the harness, the prompt generator, the bundle generator and the blinding script were built by four agents from the same protocol and disagreed on three paths, the hash format in the inputs manifest, the upload flag name (`--attach-file` concatenates text, `--upload` is native) and the pilot cluster; a fifth job unified them in `tools/layout.py`. After it, all eight test files pass (run_cell 98, blind 29, planted 24, build_inputs 39, check_cmd 28, gen_bundles 42, make_prompts 19, ladder_check 25), the inputs check confirms 102 hashes and 43 cells, and a dry-run passes for all 43 cells. A real run still refuses without `SUBMISSIONS-APPROVED` and without a browser profile (D12)
- Expected: a protocol that names its file layout so parallel tool-building does not need an integration pass
- Category: guide-gap (the protocol is prose about layout), process (parallel tool-building)
- Project-agnostic? yes
- Follow-up: protocol and scoring sheet still carry the old paths (§3.3, §6, §7, §10); RUN-CELL.md is stale; the manager must edit those next

## 2026-11-26 Doc alignment found that 24 of the 43 experiment cells wait on one operator decision

- Where: `experiment/START-HERE.md` step 5 (D13: the runquota join script and the flat-name generator)
- What happened: all twelve `RQ` cells plus the `F` and `Z` cells of `RS` and `BP` that need flat unique names depend on D13, 12 of the 19 cells of the minimum subset among them. Also: the prototype upload defaults (`max-files` 10, `accept-zip` false) would refuse `PR-F13-CG`, `RS-F-CG` and every ChatGPT `Z` cell; `budget` in the approval file is a cumulative cap, not a daily one; `check` saves `.check.json` once, so the Gemini marker must be recorded before the first `check` of `PR-M-GM`; `check_cmd.py` was weaker than Appendix A (no refusal of `--model`, `--temporary`, `--no-incognito`); the protocol text still lists three tools as "not yet written"
- Category: process (decision queue), tool-defect (`check_cmd.py`), guide-gap (protocol prose out of date)
- Project-agnostic? yes: list the decisions that gate the most work first
- Follow-up: `check_cmd.py` fixed in a following commit; D13 raised to the operator as the single highest-leverage question

## 2026-11-26 The `-v` delivery lines go to a log file, not stderr, and the digest is of trimmed text: the harness read the wrong place

- Where: `experiment/attachments-verification-2.md` (second verification of `feat/ask-real-attachments`), against `tools/run_cell.py` (reads `<cell>.stderr`) and the amendment ("logs to stderr")
- What happened: `ah ask` always logs to a file (default `$HOME/.local/share/agent-harbor/agent-harbor.log`, shared and appended by every `ah` run; `AH_LOG_FILE` or `ah --log-file` redirects; ANSI colour escapes unless `NO_COLOR=1`). The amendment says stderr, so the protocol's per-cell `.stderr` would hold none of the delivery lines and every cell would be `rejected:delivery`. The prompt digest in the log is of the trimmed prompt text, not of the file bytes (a prompt file with surrounding whitespace logs a different sha256 than the file's own), so a delivery check that hashes the file fails on a correct delivery. `delivered` lines are written before the send and say nothing about the outcome; no outcome line exists. No test pins the logging call sites: removing either `info!` call leaves all 31 tests green. Items 2 to 8 of the nine fixes hold and each has a test that goes red without the fix; item 1 holds only partly
- Expected: a delivery check that works the first time it meets a real `ah`
- Category: spec-gap (the amendment is wrong about stderr), tool-defect (harness), test-gap
- Project-agnostic? yes: verify a log contract by running the tool, not by reading its spec
- Follow-up: harness fix (per-cell AH_LOG_FILE, NO_COLOR, hash of the trimmed text); the branch author is asked to correct the amendment, add an outcome line and pin the call sites

## 2026-11-26 Test runs of the ah-cli suite leave orphan `ah-command-relay` processes that ignore SIGTERM, and a full-suite baseline needs more than 20 minutes of setup

- Where: `nixos-ci-bare-002`, after the first attachments verifier's suite runs; nextest setup script `build-workspace-bin-llm-api-proxy` (limit 1200 s)
- What happened: after the verifier ended, 18 `ah-command-relay` processes (parent init, about 5 hours old, sleeping) and nine `ah daemon serve` processes from its target directory were still alive; SIGTERM did not stop the relays, SIGKILL did. They held a 27 GB target directory and a 1.6 GB worktree open. A second verifier's full-suite runs on the branch and on the baseline both hit the 1200 s limit of the `llm-api-proxy` build step under host load (load average 90 to 640), so one run executed 0 of 7,384 tests and the baseline never ran. Cleaned up by confirmed PID and command line: the first verifier's daemons, relays and tmux server, its worktree and target directory (27 GB), and the bundle verifier's target directory (25 GB): about 54 GB freed
- Expected: a test run cleans up its helpers; a setup step has a budget that covers a cold build on a shared host
- Category: tool-defect (test harness cleanup), environment
- Project-agnostic? yes: long-lived helpers started by tests need a parent that reaps them
- Follow-up: branch suite still running; baseline to be compared on the failing tests only

## 2026-11-27 m4 out of process slots: the manager's shell and monitors died for about 90 minutes

- Where: the manager host m4 (reboot at about 14:25 EET); tool calls from about 13:35 to 15:20.
- What happened: the zahary user had used all 8000 per-user process slots, so no shell command ran (not even `echo`), and the monitor checks could not run. Cause given by the operator's helper session: about 470 background tasks in 28 sessions that never finished. After the reboot the manager window kept its name, its cron monitor was present, and nothing in this campaign was lost (all work was committed or on other hosts).
- Expected: a campaign session that depends on a monitor learns quickly that its tool is dead, and background tasks end when their work is done.
- Category: environment
- Project-agnostic? yes: a fleet manager needs a liveness signal that does not depend on the manager's own shell, and every session must stop finished background tasks.
- Follow-up: no long-lived polling loops from this session; monitor checks stay short one-shot commands. The campaign's long jobs run on nixos-ci-bare-002, not m4.

## 2026-11-29 The extractor parsed only 3 of 8 answer layouts; 77 of 118 answers gave zero findings

- Where: `tools/extract_findings.py`, `tools/make_filing_packages.py`, the round-2 and round-3 confirmation batches.
- What happened: wave-2 and coverage answers use bold-wrapped headings, bold numbered paragraphs, title-first items, lettered ids and severity section headers. The parser handled none of them, so 15 of 27 wave-2 answers and 62 of 91 round-3 answers produced no findings. Their batches were empty, the sessions reported "nothing to do", and I counted those reports as confirmation work. I did not check the "answers with no parsed findings" warning the tool prints.
- Expected: every answer yields its findings, and an unparsed answer fails the tick loudly.
- Category: tool-defect
- Project-agnostic? yes: any workspace that reads free-form reviewer answers meets this.
- Follow-up: five layouts added with tests (`c9d9c5221c`); findings rose from 273 to 614 (wave 2) and 636 to 1838 (round 3); the affected clusters were un-batched and re-sent. The pipeline tick must treat a non-empty "no parsed findings" list as a blocker, and a batch whose `file_first` is empty must not count as a confirmation report.

## 2026-11-29 Coverage clusters copied the template cluster's primer

- Where: `tools/make_coverage_clusters.py`.
- What happened: each new cluster was copied from an existing cluster of the same repository, primer included. A reviewer received a platform architecture map as the primer of a contributor-docs bundle and refused ("the material is not the design specification"), after 12 reviews had run on wrong primers.
- Expected: a new cluster carries only the material it was built from.
- Category: tool-defect
- Project-agnostic? yes.
- Follow-up: new clusters carry no primer (test added); round 3 was discarded and redone.

## 2026-11-29 A bundle over about 1.3M characters never reaches the page

- Where: `ah ask --service chatgpt` with a 1.49M-character paste.
- What happened: the review waited an hour with "delivered: nothing" and timed out in Electron; 1.22M characters had gone through. Split into 665k, 813k and 185k, all three succeeded.
- Expected: a clear error when a prompt is too large, not an hour of waiting.
- Category: tool-defect
- Project-agnostic? yes.
- Follow-up: bundles stay under about 1.0M characters; `split_oversize.py` splits by measured file size and lists single files too large to split.

## 2026-11-30: deferred driver reused session slugs after rows were removed (tool defect, mine)

After the bare-001 out-of-memory kill I removed three rows from `driver-state.tsv` and restarted the driver.
It numbered new sessions by row count, so `d082`, `d083` and `d084` were issued twice. A reused slug makes
`launch_filing.sh` replace the earlier session's host directory (`rsync --delete`) and makes
`collect_report.sh` overwrite its report. Effects: the live `d083` codetracer session lost its work
directory (it restored its four lost commits and saved a partial report: 23 of 30 findings checked); the
reprobuild-specs launch under the same name failed to start; the first `d084` (metacraft-specs batch-005)
report was overwritten and is lost (its spec commits are landed; its verdict files are not kept). Fix:
`next_number` takes the largest slug used, with a test; the duplicate rows were renamed (`d082b`, `d084b`),
and codetracer batch-023 and reprobuild-specs batch-008 were requeued under new slugs. Category: tool defect
(state handling).

## 2026-12-01: `ah ask --deep-think` cannot select the Pro mode on any profile (tool defect, not mine)

From 22:19 on 2026-11-30 every review attempt of round 15 failed on all three working ChatGPT profiles: fast
attempts (21-28 s) end with `Research brief error: Element not found: power slider or menuitemradio matching
Pro Extended | Pro (Intelligence mode option for "deep-think")` and nothing is sent; the others hang until the
one-hour timeout. Rounds 12 and 13 worked until about 18:00. Round 15 has 0 of 11 answers after three driver runs.
Likely causes: the Pro option is hidden once an account's Pro usage limit is reached, or the menu changed. Not
verified: it needs a look at the page. The fix belongs in the browser automation of agent-harbor (`ah ask`), not in
a workaround here. Category: tool defect (external UI dependency).
