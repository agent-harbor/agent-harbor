---
title: Public Telemetry Badges
status: Draft
last_updated: 2026-11-19
---

# Public Telemetry Badges

## Summary

Public Telemetry Badges provide a live, server-generated SVG telemetry card at
`GET /badges/users/:handle/telemetry.svg` (and an accompanying JSON inspection endpoint at
`GET /api/v1/users/:handle/telemetry-badge.json`) that developers can embed in GitHub profile
READMEs, repository documentation, and personal websites to showcase verified agentic
engineering throughput driven through Agent Harbor.

Every metric rendered on a telemetry badge is derived **exclusively from work executed through
Agent Harbor sessions** (`ah` executors, `.ahr` session recordings, `ah-command-trace` and
`session_git` commit attribution, `ah-workspace-delta` diff accounting, and Agent Harbor-tracked
pull requests and deep research runs). The badge pipeline **never** queries or counts general
GitHub or GitLab user activity that occurred outside Agent Harbor.

## Core Invariant: Agent Harbor-Exclusive Attribution

A telemetry badge measures what the user accomplished **through Agent Harbor**, not their
unassisted or third-party activity on a Git forge:

1. **No General Forge Activity Scraping**: The server never calls GitHub/GitLab user-events,
   contribution-graph, or commit-search APIs to populate badge counters. A commit pushed
   manually from a terminal outside `ah`, or created by an external tool not managed by an
   Agent Harbor executor, is never ingested and never increments any badge metric.
2. **Session-Origin Proof Required**: Every token count, autonomous session run, anti-halting
   recovery, web deep research brief, Git commit, pull request, and line-of-code delta (`+LOC` /
   `-LOC`) rolled up into a user badge must originate from an authenticated `.ahr` recording
   stream (`crates/ah-recorder`, `crates/ah-server/src/uploader.rs`) uploaded by an enrolled
   executor or recorded by a local/hosted Agent Harbor session owned by that user.
3. **Merge State Comes From Git; Forge Webhooks Optionally Confirm It** (operator direction
   2026-11-19): a request counts as merged when an Agent Harbor session's checkout shows its
   head on the request's target branch, or on the repository's default branch when the target
   is unknown (§1 item 5, "Merges observed in Git"; operator decision 2026-11-19), with no
   GitHub App or webhook involved; the daemon's periodic detector (☐ planned, §1 item 5,
   "Periodic detection") makes the same observation from its own fetch of the remote. That
   observation only marks a request **already recorded by an Agent Harbor session**, at a head a
   session of the same user produced or saw. When a user
   optionally connects the Agent Harbor GitHub App or GitLab integration, webhook events
   (`pull_request` / `merge_request`) additionally mark such a request forge-verified, again
   strictly as a confirmation over PRs and commit SHAs already recorded by an Agent Harbor
   session (matching `(repo_fingerprint, pr_number, head_sha)` in the session attribution
   ledger); webhook events whose commits were not produced inside an Agent Harbor session are
   dropped unconditionally.

---

## Goals

- Serve a fast, deterministic, dependency-free SVG telemetry badge at
  `GET /badges/users/:handle/telemetry.svg?window=7d|30d|90d&theme=dark|light` from
  `ah-rest-server` (`crates/ah-rest-server/src/handlers/badges.rs`) and `agent-harbor.com`.
- Enforce strict Agent Harbor-exclusive attribution for all LLM, session, research, and Git
  throughput metrics by extending the `.ahr` recording pipeline and `ah-analytics` processor.
- Provide granular, default-off privacy and opt-in controls so users explicitly choose which
  metric categories appear on their public badge without ever leaking private repository names,
  organization names, branch names, file paths, commit messages, or prompts.
- Support HTTP edge caching (`ETag`, `Cache-Control: public, max-age=300, stale-while-revalidate=3600`)
  and GitHub image proxy compatibility.

## Non-Goals

- Replacing the interactive TUI or WebUI Session Analytics screens (specified in
  [`Session-Analytics.md`](Session-Analytics.md) and [`WebUI-PRD.md`](WebUI-PRD.md)).
- Counting general GitHub/GitLab contributions made outside Agent Harbor sessions.
- Exposing per-repository or per-prompt breakdowns on unauthenticated public endpoints.

---

## End-to-End Attribution Architecture

```
+-----------------------------------------------------------------------------------+
| Enrolled Executor / Workstation Daemon (ah-server)                                |
|                                                                                   |
|  1. Agent runs inside AH session (sandbox / worktree / VM)                        |
|  2. LLM proxy / capture records LlmRequest token usage (in / out / cached)        |
|  3. Anti-halting watchdog records PreventedHalt episodes                          |
|  4. ah-command-trace + session_git + ah-workspace-delta observe git commits,      |
|     diff stats (+additions / -deletions), tracked LOC/tests, and gh/gitlab-cli PR refs    |
|  5. At finalization session_git checks the owner's open requests against each    |
|     one's fetched target branch, else default branch (merges observed in Git)     |
|  6. Recorder writes SessionGitCommit, SessionPullRequest (+ MergeObserved) &      |
|     DeepResearchBrief frames into events.ahr and streams via AhRecordingToken     |
+-----------------------------------------+-----------------------------------------+
                                          |
                                          v
+-----------------------------------------------------------------------------------+
| Hub / Platform Server (ah-rest-server + ah-analytics + ah-local-db)               |
|                                                                                   |
|  1. /api/v1/sessions/{id}/recording/append & /finalize verify executor SVID/token |
|  2. MetricProcessor runs Token, PreventedHalts, GitThroughput & DeepResearch      |
|     derivations into session-tier analytics store                                 |
|  3. Deduplicated per-user ledger (badge_attributed_commits / badge_attributed_prs)|
|     ensures each (user_id, repo_fingerprint, commit_sha) is counted at most once  |
|  4. Merge observations mark existing AH-attributed PR rows merged; an optional    |
|     GitHub/GitLab webhook listener marks them forge-verified merged, never        |
|     admitting non-AH commits or PRs                                               |
|  5. GET /badges/users/:handle/telemetry.svg checks user opt-in policy and         |
|     renders cached 880x232 SVG with ETag + Cache-Control                          |
+-----------------------------------------------------------------------------------+
```

### 1. Session-Level Git & PR Attribution in `.ahr` Recordings

When an Agent Harbor session executes on an enrolled executor, local daemon, or cloud VM:

1. **Baseline Snapshot (`session_git` & `ah-workspace-delta`)**:
   At session launch, `session_git` (`crates/ah-rest-server/src/session_git.rs`) records the
   starting `HEAD` OID (`start`) for each workspace repository (`crates/ah-repo`).
2. **Command Trace & Ref Observation**:
   During execution, the command-trace interceptor (`crates/ah-command-trace-server`) and
   periodic/final `session_git` inspection observe every `git commit`, `git merge`, `git cherry-pick`,
   and CLI PR operation (`gh pr create`, `gh pr merge`, `gitlab-cli mr create`) performed by processes
   inside the session cgroup/job object, as well as the `start..end` commit range on session
   finalization.
3. **Privacy-Preserving Repository Fingerprint**:
   Before emitting telemetry frames, the executor canonicalizes the repository remote URL
   (normalizing `git@github.com:org/repo.git` and `https://github.com/org/repo` to
   `github.com/org/repo`) and computes a keyed or domain-separated SHA-256 digest:
   `repo_fingerprint = hex(SHA256("ah-badge-repo-v1:" || canonical_remote_or_root_commit))`
   Raw repository names, file paths, and commit messages are **not** included in the badge
   attribution record (a commit's message travels only as its private digest, item 4).
   - **Canonical remote** (`crates/ah-badge-attribution/src/identity.rs`): every URL form Git
     accepts (`scheme://[user[:password]@]host[:port]/path` for `ssh`, `git`, `http(s)`,
     `ftp(s)`, `git+ssh`, and the scp-like `[user@]host:path`) maps to `host/path`: the scheme,
     user info and port are dropped, host and path are lowercased (GitHub, GitLab and Gitea
     resolve owner and repository names case-insensitively), a leading `/` or `~/`, a trailing
     `/` and a trailing `.git` are removed, and repeated slashes collapse. A local path or
     `file://` URL has no canonical form.
   - **Which remote**: `origin`, else the first other remote by name with a canonical form, read
     from the repository's own `remote.<name>.url` (no `insteadOf` rewriting). A repository with
     none is identified by its root commit (the smallest id when its history has several roots),
     which every clone of that history shares; one with neither (unborn, no remote) is not
     attributed.
   - **Project fingerprint**:
     `project_fingerprint = hex(SHA256("ah-badge-project-v1:" || identity))`, where the identity is
     that of the Git repository at the session's workspace root when the workspace root is
     one, and otherwise the repository's own. Every member of a multi-repository workspace
     therefore shares one project fingerprint, and the domain prefix keeps a project and a
     repository with the same identity apart.
4. **Recorded `.ahr` Event Payloads**:
   The session recorder (`crates/ah-server/src/recorder.rs`) appends typed attribution events to
   `events.ahr` (and maps them to `ah_rest_api_contract::SessionEvent` variants):
   - `SessionGitCommitAttributed`:
     - `session_id`: UUID / session identifier
     - `repo_fingerprint`: 64-hex-char SHA-256 digest of the repository identity
     - `project_fingerprint`: 64-hex-char SHA-256 digest of the project identity
     - `commit_sha`: 40-hex-char or 64-hex-char Git object ID created during the session
     - `parent_shas`: parent commit OIDs
     - `authored_at`: RFC 3339 timestamp
     - `lines_added`: `u64` (`git diff-tree --numstat` additions excluding binary files)
     - `lines_removed`: `u64` (`git diff-tree --numstat` deletions excluding binary files)
     - `doc_lines_delta`: `i64` (net line delta in documentation paths: `*.md`, `*.org`, `*.rst`, `docs/**`, `specs/**`; SSZ carries it as the two's-complement bits of a `u64`, since SSZ has no signed integer)
     - `timestamp`: Unix seconds at which the commit was observed (every `SessionEvent` carries one)
   - `SessionGitCommitPatchId`, emitted right after the `SessionGitCommitAttributed` it refines, for a commit that has a patch of its own (not for a merge or an empty commit). It is a separate event, not a field of the commit event, because runners send events to the daemon as SSZ and the commit event keeps the layout earlier builds decode ([Live-Upgrades.md](Live-Upgrades.md) LU-AREQ7); a build that predates it drops it and still counts the commit:
     - `session_id`, `repo_fingerprint`, `commit_sha`: those of the commit event it refines
     - `patch_id_sha256`: 64-hex-char blinded patch id, `hex(SHA256("ah-badge-patch-v1:" || patch_id))`, where `patch_id` is what `git patch-id --stable` prints for the commit's `git diff-tree -p -M --root` patch. The patch reaches `git patch-id` byte for byte, with no text conversion, so a patch of non-UTF-8 text has the id Git gives it; ids of non-UTF-8 patches recorded before 2026-11-14 were computed from a lossy UTF-8 conversion, so such a change recorded before that date and rebased or cherry-picked after it may count twice, once. A rebase, cherry-pick or `git am` that replays the same change keeps it while the commit id changes. It is private data like the fingerprints (§ "Privacy & Redaction Rules", item 4)
     - `timestamp`: the commit event's
   - `SessionGitCommitMessageDigest`, emitted right after the commit event it refines (after its `SessionGitCommitPatchId`, when there is one), for every commit whose canonical message is not empty, merges and empty commits included. A separate event for the same reason as `SessionGitCommitPatchId`; a build that predates it drops it and still counts the commit:
     - `session_id`, `repo_fingerprint`, `commit_sha`: those of the commit event it refines
     - `message_digest_sha256`: 64-hex-char private message digest, `hex(SHA256("ah-badge-msg-v1:" || canonical_message))`. The canonical message is the commit's subject and body (`git show -s --format=%B`) normalized as [`git stripspace`](https://git-scm.com/docs/git-stripspace) does without `--strip-comments`, after line endings are unified: CRLF and lone CR become LF; trailing whitespace (spaces and tabs, what Git's `isspace` matches; a vertical tab, form feed or non-ASCII space such as U+00A0 is kept, as Git keeps it) is removed from every line; runs of blank lines collapse into one and leading and trailing blank lines are removed; every line, the last included, ends with one LF. Case, inner whitespace, comment-like lines and trailers (`Signed-off-by:`, `Change-Id:`, …) are kept: a trailer is part of what the author wrote and some (`Change-Id:`) exist to tell changes apart, so stripping them would let commits that differ only there match, while keeping them only means a rebase that adds one (`git rebase --signoff`) is counted twice, the error that never hides a distinct commit. A message that is empty after normalization has no digest (it would match every other empty message). The message itself never leaves the executor. The digest is private data like the fingerprints and the patch id: a short or common message can be confirmed by hashing a guess (§ "Privacy & Redaction Rules", item 4)
     - `timestamp`: the commit event's
   - `SessionPullRequestAttributed`:
     - `session_id`: UUID / session identifier
     - `repo_fingerprint`: 64-hex-char digest
     - `forge_kind`: `github` | `gitlab` | `gitea` | `other`
     - `pr_number`: `u64`
     - `head_sha`: commit OID at the tip of the PR branch created/updated by the session
     - `state`: `opened` | `updated` | `merged`
     - `observed_at`: RFC 3339 timestamp
     - `timestamp`: Unix seconds (the same instant as `observed_at`)

     `head_sha` is empty when the session's checkout does not show the request's head: a request
     merged or edited by number or URL rather than from its branch, or one in a repository that
     is not the command's checkout.

   - `SessionPullRequestMergeObserved`, emitted at session finalization after the session's
     commit attribution, for each request of the session's owner that the session's checkout
     shows merged into its target branch (item 5, "Merges observed in Git"). It only marks a
     request the owner's ledger already has (§2 item 2); it never makes the ledger admit one:
     - `session_id`: the finalizing session
     - `repo_fingerprint`: the request's 64-hex-char repository digest
     - `forge_kind`: `github` | `gitlab` | `gitea` | `other`
     - `pr_number`: `u64`
     - `head_sha`: the request head the check was made for (the latest head the owner's sessions
       observed on the request)
     - `evidence`: `ancestor` | `patch_ids` | `combined_patch_id`, which check showed the merge
     - `timestamp`: Unix seconds at which the merge was observed

     It carries no repository, branch or remote name and no patch id.

   - `SessionPullRequestBaseBranch`, emitted right after the `SessionPullRequestAttributed` of a
     forge CLI command that names the request's base (target) branch (item 5, "Command trace";
     operator decision 2026-11-19), and only then. It is a separate event, not a field of the
     request event, for the reason `SessionGitCommitPatchId` is: the request event shipped in a
     fleet pin and runners send events to the daemon as SSZ, so its layout is frozen
     ([Live-Upgrades.md](Live-Upgrades.md) LU-AREQ7). A build that predates it drops it, and its
     request's merge is then decided by the default branch, as before:
     - `session_id`, `repo_fingerprint`, `forge_kind`, `pr_number`: those of the request event it
       follows
     - `base_branch`: the branch name exactly as the command line gave it, when it is a **plain
       ref name** (`ah_rest_api_contract::is_plain_ref_name`): at most 255 bytes; no leading
       `-`; no `..`, `@{`, space, control character or any of `~ ^ : ? * [ \`; not `@`; no
       trailing `.`; and every `/`-separated component non-empty, not starting with `.` and not
       ending in `.lock` ([`git check-ref-format`](https://git-scm.com/docs/git-check-ref-format)
       for a branch, plus the leading `-` and the length bound). A command whose base is not one
       records no base (its request event is still recorded), and a reader ignores such an event,
       so the name can never reach `git` as an option or as revision syntax. The name is private
       data (§ "Privacy & Redaction Rules", item 4)
     - `timestamp`: the request event's

     The latest base recorded for a request, by any session of its owner, is the request's base.

   - `SessionRepoInventorySample`:
     - `session_id`: UUID / session identifier
     - `repo_fingerprint`: 64-hex-char digest
     - `tracked_code_loc`: `u64` (total tracked non-blank, non-vendored lines of code in the workspace repository at session end)
     - `tracked_doc_loc`: `u64` (total tracked documentation lines in `docs/`, `specs/`, `milestones/`, `*.md`, `*.org`)
     - `tracked_test_count`: optional `u64`: the test count `cargo-test-catalog` or the session's test runner reported. When neither reported one the count is **unknown**, which is not 0: the field is absent from the JSON payload (`Option<u64>`, omitted when `None`) and SSZ carries it as `Union[None, uint64]`, so a reported 0 and an unknown count stay distinct. No count is inferred from the source text (for example from lines that look like test declarations). Today no producer reports one, so every sample's count is unknown.
     - `timestamp`: Unix seconds of the sample

     Line counts are of non-blank lines (`git grep -I`, binary files skipped) in the session's
     end tree. "Vendored" paths, excluded from every count, are any path under a `vendor/`,
     `third_party/`, `third-party/`, `node_modules/` or `.yarn/` directory.

   - `SessionDeepResearchCompleted`:
     - `session_id`: UUID / session identifier
     - `provider`: `chatgpt_pro` | `gemini_deep_research` | `claude_research` | `perplexity` | `other`
     - `brief_id`: stable hash of the produced research brief artifact (`hex(SHA256("ah-badge-brief-v1:" || brief))`, item 6)
     - `completed_at`: RFC 3339 timestamp
     - `timestamp`: Unix seconds

   The four variants are appended after every earlier `SessionEvent` variant, so their SSZ
   union indices are new and every earlier one is unchanged (`specs/Session-Events.md`); so are
   `SessionGitCommitPatchId`, `SessionGitCommitMessageDigest`,
   `SessionPullRequestMergeObserved` and `SessionPullRequestBaseBranch`, each appended last when
   it was added.

5. **Which commits and requests are the session's** (`crates/ah-badge-attribution`):
   - **Range at finalization** (`session_git`): at launch the inspection records, per workspace
     repository, its `HEAD` and the commit every ref points at (branches, tags, remote-tracking
     refs), and the session's start time. At finalization it records the end `HEAD` and attributes
     the commits reachable from it but from neither the launch `HEAD` nor any launch ref tip, and
     committed at or after the session's start — so neither history that existed at launch, on
     any ref, nor work another party committed before the session and the session merely fetched,
     is ever counted. At most 10,000 commits per repository (the newest) are attributed. A
     repository that joined the workspace during the session (a clone, a nested checkout)
     brought its history with it and contributes no range commits, only its inventory sample.
     The events are produced once, by the call that wins the inspection's finalization.
   - **Command trace**: a traced `git commit`, `merge`, `cherry-pick`, `revert`, `am` or `rebase`
     (honouring `git -C <dir>` and `--work-tree`) that exits 0 attributes `HEAD`'s first-parent
     chain back to the first commit committed before the command started; a fast-forward that
     created nothing attributes nothing. A traced `gh pr create|merge|edit|ready|reopen` or
     `glab` (also run as `gitlab-cli`) `mr create|new|merge|accept|update|reopen` that exits 0
     attributes the request its output reports (a request URL, else `pull request [OWNER/REPO]#N`
     / `!N`), else the number its command line names; the repository is the one the URL or
     `-R/--repo` names, else the checkout's. Read-only commands (`gh pr view`, `list`, …) and
     failed commands attribute nothing. Only the command line and the command's own output are
     read; no forge API is called.
     **Base branch.** Such a command that names the request's base (target) branch also records
     it (`SessionPullRequestBaseBranch`, item 4): `gh pr create` and `gh pr edit` with
     `-B`/`--base` ([gh pr create](https://cli.github.com/manual/gh_pr_create),
     [gh pr edit](https://cli.github.com/manual/gh_pr_edit)), `glab mr create` (or `new`) with
     `-b`/`--target-branch` and `glab mr update` with `--target-branch`
     ([glab mr create](https://gitlab.com/gitlab-org/cli/-/blob/main/docs/source/mr/create.md),
     [glab mr update](https://gitlab.com/gitlab-org/cli/-/blob/main/docs/source/mr/update.md)),
     in each spelling the CLIs' flag parser accepts (`--base x`, `--base=x`, `-B x`, `-Bx`), the
     last one winning. Every such command records it, never deduplicated, so a base changed back
     to an earlier value is the latest again. A command that names no base records none: the
     base the forge then chose (the repository's default branch, or a CLI's per-branch setting)
     is unknown.
   - **Line counts** follow `git diff-tree -r -M --numstat --root`: binary files are excluded,
     renames are detected so a moved file counts only its edits, a root commit counts its tree as
     added, and a merge commit counts zero lines (its merged-in lines belong to the merged
     commits, which may not be the session's).
   - The same commit may be recorded by both producers; readers deduplicate (below).
   - **Merges observed in Git** (operator direction 2026-11-19: git primary, webhooks optional).
     At finalization, after the range attribution and under the same conditions (no event is
     produced for a session `session_git` does not inspect: a VM, devcontainer, remote-host or
     base-snapshot session), the call that wins the finalization checks the requests of the
     session's owner (§2 "Who the user is") that are still open: those the owner's sessions
     opened (an `opened` observation; a request only `updated` is not one the ledger holds) and
     that no session merged or observed merged, folded from the owner's stored session events as
     the ledger folds them, each with its latest non-empty head `H` (none without one) and its
     latest recorded base branch (none when no command named one). The finalizing session's own
     requests are among them. For each workspace repository whose end was captured and each such
     request:
     - **Target branch** (operator decision 2026-11-19: the request's target branch, recorded
       from the command that named it, with the default branch as the fallback when it is
       unknown). The request's repository is the remote of the checkout whose canonical URL
       (item 3) gives the request's `repo_fingerprint` (`origin` first, then the others by name;
       a fork's request on its upstream is decided by the `upstream` remote). The commit `D` that
       decides is:
       1. when the request has a recorded base branch `T` (item 4, `SessionPullRequestBaseBranch`),
          the one `refs/remotes/<remote>/<T>` names, for the first such remote that has that ref:
          the target branch as the checkout last fetched it;
       2. otherwise the one `refs/remotes/<remote>/HEAD` names, for the first such remote that has
          it: the default branch as the checkout last fetched it.

       A recorded base whose remote-tracking ref the checkout does not have (a branch it never
       fetched, or one deleted after the merge) counts as **unknown**, so the default branch
       decides, as it does for a request whose base no command named. So does a base or remote
       name that is not a plain ref name (item 4): neither is ever passed to `git`, which
       receives only the full ref name `refs/remotes/<remote>/<branch>`. Only remote-tracking
       refs are read, never a local branch, and nothing is fetched, so a request merged only
       locally, or merged on the forge but not yet fetched, is not observed; a checkout without
       either ref observes nothing for the request. A request is observed at most once per
       finalization, by the first repository that shows it merged. Which ref decides is one
       function (`ah_badge_attribution::merge::deciding_commit`).

     - **Checks**, with `B` the merge base of `H` and `D`, the first that holds giving the
       `evidence`: (1) `ancestor`: `H` is an ancestor of `D` (a merge commit or a fast-forward);
       (2) `patch_ids`: `B..H` has at least one non-merge commit with a patch, and every such
       commit's patch id is that of some non-merge commit of `B..D` (a rebase merge; a partial
       cherry-pick is not a merge); (3) `combined_patch_id`: the **combined patch id**, the id
       `git patch-id --stable` prints for `git diff-tree -p -r -M B H` (the whole change of the
       request, under the options the per-commit patch id of item 4 uses), is that of some
       non-merge commit of `B..D` (a squash merge). Patch ids are compared as their blinded
       digests and never leave the check. `B..D` is read up to its newest 10,000 non-merge
       commits; a request whose `B..H` has more than 10,000 non-merge commits is judged by checks
       1 and 3 alone. A head whose object the checkout does not have, or with no history in
       common with `D`, is not observed.
     - **Trust.** The checks read the session's own checkout; the observation can only mark a
       request the owner's sessions recorded, at a head they produced or saw (§2 item 2), and a
       user who wants forge-confirmed merges alone sets `require_forge_verified_commits`
       (§ "Configuration Schema").
     - **Periodic detection** (☐ planned, badge milestone M6; approved 2026-11-19 by operator,
       relayed by fm-mgr). Besides the finalization check, the daemon (and a single-tenant
       server) runs the same checks periodically as a consumer of the
       [repository state fetcher](Repository-State-Fetcher.md#badge-merge-detection-public-telemetry-badges-m6-the-periodic-detector),
       so a request merged after its last session ended is observed within one fetch interval
       instead of at the next finalization that happens to look. The candidates are the same open
       requests, of the owners of the sessions recorded on that machine, folded the same way. `D`
       is chosen by the same rule and the same function (`deciding_commit`): the recorded target
       branch, else the default branch, read from the fetcher's model of the remote (what its last
       round confirmed) instead of a checkout's remote-tracking refs. The checks run in the
       fetcher's mirror, with the session's checkout as a transient alternate when the head is only
       there. Such an observation belongs to no session; §2 item 2, "Session-less merge
       observations", says where it is recorded. As implemented (amended in M6, approved 2026-11-24 by operator,
       relayed by fm-mgr): the checkout is one this machine's fetcher maps to the request's remote (the fold
       does not say which session saw the head), used as the alternate whenever one exists so a
       blob-less mirror's missing blobs are read from it first; the candidates are those of
       requests opened within the badge's longest window (90 days); a candidate is judged when its
       deciding commit moved since it was last judged, which the detector remembers in its process
       alone; and the detector runs only where the fetcher runs (the daemon and a single-tenant
       server), never on a multi-tenant or real-hosted server. Configurable (operator decision
       2026-11-24, D7, relayed by fm-mgr; keys, bounds and readers: approved 2026-11-26 by operator, relayed by fm-mgr): the cadence
       of the full pass (default one minute, at least 10 seconds) and the lookback (default and
       at most 90 days) are the daemon-wide keys `badges.merge-detector-interval` and
       `badges.merge-detector-lookback`
       ([Configuration.md § `[badges]`](Configuration.md#badges-section)), read only from the
       system, managed and user files; a refused value turns the detector off, not the daemon.

6. **Deep research briefs** (`ah ask --deep-research`, which `ah research` delegates to): when
   the run is inside a recorded Agent Harbor session — the recorder's IPC endpoint is in its
   environment (`AH_RECORDER_IPC_SOCKET`) — `ah ask` sends the recorder one `DeepResearchCompleted`
   IPC request (`specs/ah-agent-record.md` § "Snapshot IPC") per provider whose brief completed
   without an error and with non-empty content. The request carries only the provider, the
   brief id and the completion time; the recorder records it as a `SessionDeepResearchCompleted`
   event under **its own** session id (a request never names a session, and a recording without
   a session id refuses it) in `events.ahr` and to the daemon.
   - `brief_id = hex(SHA256("ah-badge-brief-v1:" || brief))`, computed by `ah ask` over the
     answer text; the brief never leaves `ah ask`. The recorder refuses a `brief_id` that is not
     64 lowercase hex characters.
   - `provider` maps the service that answered: ChatGPT → `chatgpt_pro`, Gemini →
     `gemini_deep_research`, Claude → `claude_research`, Perplexity → `perplexity`, any other
     service and every local agent → `other`.
   - Recording is best effort: a recorder that is absent, refuses or does not answer within 3
     seconds never fails the ask. Outside a recorded session nothing is recorded.
   - **SDK asks** (`POST /api/v1/ask`, the SDK's `ask()`) are attributed to the calling session
     when it is identifiable, and only then. The session is identified by the SDK token's signed
     `sessionId` claim, which the server adds only to a token minted for one session's launch
     (`specs/Task-Orchestration-SDK.md` § "Authentication and scope", "The session claim"). When
     the claim names a session of the token's task in the token's tenant, the server records one
     `SessionDeepResearchCompleted` event per provider whose brief completed (no error, non-empty
     content) for a `deep-research` ask, with the same `brief_id` and `provider` mapping as
     above, computed in the server over the answer text it returns. It adds each event to that
     session (its durable event log and `events.ahr`) and never records the brief. Nothing is
     recorded for a token without the claim (the `ah exec` workflow loop's, a REST caller's),
     for a claim naming a session of another task or tenant, or for an `instant` or `deep-think`
     ask. Recording is best effort and never fails or changes the ask's response.

### 2. Server-Side Verification & Deduplication

When `ah-rest-server` receives recording frames via `POST /api/v1/sessions/{id}/recording/append`
or `/finalize`:

1. **Upload Authentication**:
   On multi-executor and self-hosted setups, the request is authenticated via the session-scoped
   `AhRecordingToken` (`specs/Self-Hosted-Fleet.md` §3.4) or the authenticated user's session
   context, binding the uploaded `.ahr` stream to the session owner (`user_id`) and the assigned
   `executor_id`.
2. **Commit & PR Deduplication Ledger**:
   Because an agent may rebase, cherry-pick, or inspect the same branch across multiple sessions,
   `ah-local-db` maintains two idempotent attribution tables keyed by user and repository:
   - `badge_attributed_commits`: primary key `(user_id, repo_fingerprint, commit_sha)` plus a
     secondary deduplication key on `(user_id, repo_fingerprint, patch_id_sha256)` so rebasing a
     commit created in an earlier Agent Harbor session updates the commit SHA without
     double-counting `lines_added` or `lines_removed`.
   - `badge_attributed_prs`: primary key `(user_id, repo_fingerprint, forge_kind, pr_number)`,
     recording `first_session_id`, `latest_head_sha`, `status` (`opened` | `merged`), and
     `forge_verified` (`bool`).
   - **Who the user is**: a session belongs to the user who created its task
     (`tasks.created_by_user_id`, the per-user attribution key). On a single-user installation a
     session of a task with no recorded creator belongs to the installation's **local owner**:
     the deployment owner, the one principal the CLI's `ah login` session and the WebUI sign-in
     authenticate as ([Self-Hosted-Fleet.md](Self-Hosted-Fleet.md) §3.1, "the deployment's
     fixed owner id"; the same principal self-enrollment anchors a machine to). A task that an
     `[auth.api_keys]` key attributed to a named user ([Remote-Mode.md](Remote-Mode.md)) stays
     that user's. On a multi-tenant deployment a session of a task with no recorded creator
     belongs to no user's ledger or badge.
   - **Commit ledger rules**: a commit id already in the user's ledger for that repository only
     widens the row's first and last observation times, and gives the row the observation's
     patch id when the row has none (a commit first recorded before patch ids existed, or
     replayed before its `SessionGitCommitPatchId` event). When another row of the repository
     already holds that patch id, the two rows are one change counted twice and merge into one:
     the merged row keeps the line counts, first session and organization of the form observed
     first, the earliest first and latest last observation times, and the id observed most
     recently. Otherwise a row with the same
     `patch_id_sha256` in the same repository is the same change under a new id: nothing more
     counts, and the row's `commit_sha` becomes the id observed most recently (by the event
     `timestamp`), so replaying sessions in any order leaves the same row. An observation
     without a patch id whose commit id no row holds takes the patch id an earlier observation
     of that id carried (one commit id has one patch id; "Joining a commit's observations to its
     row" below) and matches the row of a rebased form by it in the same way, so a commit event
     that reaches the server before its patch id event, after a rebase moved the row to a newer
     id, does not count the change again. Otherwise the commit
     is new and counts. A row keeps the line counts of its first observation; the same change
     in another repository (a different `repo_fingerprint`) is a different commit, and commits
     without a patch id never match by change. A commit counts in the rolling windows at the
     earliest time any session observed any of its forms (`first_observed_at`).
   - **Commits without a patch id** (operator decision 2026-11-12): a row with no patch id — one
     recorded before patch ids existed, a merge, an empty commit, or a commit whose patch id
     could not be read — cannot be matched by change, so it is matched by message. Each row stores
     the `message_digest_sha256` it was first observed with (§1, `SessionGitCommitMessageDigest`);
     a row without one (recorded before digests existed) gains it when a later session observes
     the same commit id, or the same change, with one, and a merge into the patch holder keeps
     the holder's digest or takes the merged row's. A stored digest is never replaced. The ledger
     keeps every row; the rule is applied when the rollup counts the rows that feed the badge
     (after the organization rule below), so a row that gains a digest or patch id later is
     matched from then on:
     - a row with no patch id counts only if no other row of the same user and
       `repo_fingerprint` with an equal message digest, ranking before it, has a
       `first_observed_at` at most **14 days** (1 209 600 s, inclusive) from its own. Rows rank by
       having a patch id (those first: their change is already deduplicated by it), then by
       `first_observed_at`, then by commit id. The first-ranked such row absorbs it; a row
       absorbed by a row that is itself absorbed belongs to that row's absorber, so a chain of
       duplicates counts once. A row with a patch id is never absorbed, and a row without a
       digest neither absorbs nor is absorbed: it counts once on its own;
     - the counted commit reads as one row that saw every observation of what it absorbed, as in
       the patch-id merge above: the earliest `first_observed_at` (the time it counts at in the
       windows) and latest `last_observed_at` of its members, and the line counts, first session
       and organization of the member observed first;
     - the timestamp compared is `first_observed_at`, not the commit's author or committer date:
       the ledger already counts commits by it, every legacy row has it, and the agent cannot
       set it (author and committer dates are whatever the commit says, `GIT_COMMITTER_DATE`
       included). The window is 14 days because a rebase or re-creation of a commit (a feature
       branch rebased onto its base, a merge re-created by `git rebase --rebase-merges`)
       normally happens within one review cycle of the original, while independent commits that
       share a whole message (subject and body) in one repository within two weeks are rare
       outside generic messages (`wip`, `Merge branch 'dev'`); for those the cost is that two
       commits count once, an undercount of the public total, never an overcount. The windows
       the badge shows (up to 90 days) are much longer, so a shorter match window would leave
       most late rebases double-counted.
   - **Request ledger rules**: `opened` and `merged` observations create or fold into the row;
     `merged` is final, the earliest opening and merge times are kept, and `latest_head_sha`
     is the most recently observed non-empty head. An `updated` observation only refreshes the
     head of a request already in the ledger: the ledger admits no request on an update alone.
   - **Merge observations** (`SessionPullRequestMergeObserved`, §1 item 5) are update-only too.
     One changes only the observing session owner's own row of the request (same user,
     `repo_fingerprint`, `forge_kind` and `pr_number`), and only when its `head_sha` is the row's
     `latest_head_sha` or a commit of that user's commit ledger in the repository (the rule a
     forge confirmation matches by, item 3). It sets `status = 'merged'` and keeps the earlier of
     the row's merge time and the observation's `timestamp`; it leaves `forge_verified`, the head
     and the row's organization as they are, inserts nothing, and a repeat changes nothing.
     Wherever a set of observations is written together (a session's events at ingest, all of an
     owner's sessions at materialization), the merge observations are written after every
     commit and request observation, so one finds the row of a request that another session of
     the set opened.
   - **Session-less merge observations** (☐ planned, badge milestone M6; operator decision
     2026-11-19, option (a), relayed by fm-mgr). A merge the periodic detector observes (§1
     item 5, "Periodic detection") is not a session event and is recorded in no session's
     recording. It carries the fields of `SessionPullRequestMergeObserved` without
     `session_id`: `repo_fingerprint`, `forge_kind`, `pr_number`, `head_sha`, `evidence` and
     `timestamp` (when the fetch round that showed the merge confirmed it). The daemon applies it
     to its own ledger through the update-only rule above, for the owner whose request it was a
     candidate for. Where that user's badge ledger is on another server (the hosted plane, or the
     server the user's sessions upload their recordings to), the daemon sends it there with
     `POST /api/v1/user/badge-observations` (§ "HTTP Endpoints & Caching Contract", item 4) under
     the user's own credential, and that server applies the same rule to the caller's own rows
     only. A delivery that fails is retried later; the rule is idempotent, so a repeat changes
     nothing. It carries no repository, branch or remote name, no URL and no patch id. The
     daemon delivers an observation to **each server that holds one of the request's own
     sessions, and to no other** (_Approved 2026-11-24 by ZK (badges D6: deliver to the servers
     the daemon streams sessions to)._ The routing, access and queue rules below: _Approved
     2026-11-26 by ZK (badges M6: observation routing, access and queue)._):
     - _The request's own sessions_ are the sessions of the candidate's owner whose recorded
       events opened or updated the request or named its base branch (the sessions the fold
       read it from).
     - _Holds_ means the daemon streamed the session there and the server acknowledged at least
       one of its records: for a `[servers.<name>]` catalog server (Self-Hosted-Fleet M20,
       `direct_upstream`), the session's outbox for that server
       (`<recordings>/<session>/upstream/<name>.json`) counts one acknowledged record or more and
       was not given up (a server that refused the session, or answered that it deleted it,
       does not hold it); for the `--remote-server` uploader (M10), the session's upload marker
       (`<recordings>/<session>/events.ahr.uploaded`, written when the server first acknowledges
       a batch) exists.
       The daemon knows this per session from those files, which it already keeps to resume
       uploads; a server that holds none of the request's sessions is sent nothing, so no
       server learns of a request another server holds.
     - _Access_: a catalog server is reached over its pooled connection
       (`ServerConnectionPool::client`), under the same access the sessions are streamed with:
       the user's `ah login` session for that URL, else the catalog entry's API key, else none
       on an unauthenticated single-user hub, where the route takes the local owner (§ "HTTP
       Endpoints & Caching Contract" item 4). A server offline at the time is retried. The
       `--remote-server` delivery is installed as before only when the uploader uses the user's
       `ah login` credential (not an `AH_REST_TOKEN` or `AH_REST_BEARER` token, not none).
     - _Queues_: one per server, at most 4,096 observations each (past it the oldest are
       dropped, logged); each attempt bounded to one minute; every queue is attempted at each
       pass, concurrently, so a failing or silent server delays no other; the queue of a
       server removed from the catalog is dropped. Nothing is stored on disk.
       A daemon with no such server applies its observations to its own ledger only. A failed
       delivery is retried at the detector's next pass (`badges.merge-detector-interval`, one
       minute by default); nothing is stored for it, because the observation is in no session's
       events: after a restart the detector finds the request open in the fold again, observes it
       again and delivers it again, which the rule makes harmless.
   - **Organization of a row**: beside each deduplicated commit and request row the ledger
     keeps one observation per organization whose sessions observed it (`org_id`, the time of
     that organization's first observation, and the line counts it observed), written by the
     same idempotent writes. The row counts when at least one of its observing organizations
     feeds the user's badge (§ "Badge Scope Across Organizations"), under the earliest such
     observation, whose time and counts it takes; the choice is made at materialization from
     the current opt-outs and hidden organizations. So a commit that sessions of two
     organizations observed keeps counting when one of them opts out or is hidden, with no
     further session activity, and counts again under the first when it opts back in; one only
     an excluded organization observed does not count. _Approved 2026-12-04 by ZK (badges M8: per-organization observations behind a deduplicated row)._
     The observations in detail (_Approved 2026-12-06 by ZK (badges M8: observation relations, joining a row, requests, ties)._):
     - _Relations._ A commit's observations are `badge_commit_org_observations` (user, repository,
       the commit id the organization observed, `org_id`, the commit's patch id once known, the
       first observation time, and the added, removed and documentation line counts of that
       first observation); a request's are `badge_pr_org_observations` (user, repository, forge,
       number, `org_id`, the first observation time). Both are badge relations (§ "Badge Scope
       Across Organizations", hosted posture). A row's own `org_id` stays the organization of its
       first recorded observation; no observation moves it.
     - _Joining a commit's observations to its row._ An observation names the commit id it
       observed, not the row's current id (a rebase moves the row to a newer id, and two rows of
       one change merge, item 2 above): it belongs to the row with that id or with its patch id.
       Every observation of a commit id that lacks a patch id takes the one any observation of
       that id carries, so an observation recorded before the commit's patch id event reached the
       server still joins the row of a rebased form.
     - _Requests._ A request has no line counts, and its opening and merge times are the
       request's own (item 2): its observation decides only whether and under which organization
       the request counts. `opened`, `merged` and `updated` observations are recorded as the
       observing organization's (an `updated` one only for a request the ledger has); a merge
       observed in Git, a session-less merge and a forge confirmation record none, as they leave
       the row's organization as it is.
     - _Ties and older rows._ Of two observations with the same time the one of the smaller
       organization id counts. A row with no recorded observation of its own `org_id` (one the
       migration's seed could not read, such as on a hosted database whose ledger is under
       forced row security) counts that organization as an
       observation with the row's own time and counts; a row without an `org_id` counts once an
       organization's session observes it.
3. **Merge State: Git Detection, Optional Forge Verification**:
   A request counts as merged once a session observed its merge in Git (§1 item 5, the ledger
   rule of item 2) or a session merged it through the forge CLI; neither needs a forge webhook.
   The forge webhooks below are an optional, additional path: they mark a row
   `forge_verified`, which only `require_forge_verified_commits` reads (§ "Configuration
   Schema").

   When a repository has the Agent Harbor GitHub App or GitLab webhook configured, an incoming
   `pull_request` (`action = closed`, `merged = true`) or `merge_request` (`action = merge`)
   event computes `repo_fingerprint` and looks up `(repo_fingerprint, forge_kind, pr_number)`
   in `badge_attributed_prs`, together with the merged head commit:
   - If a matching row **already exists** (meaning an Agent Harbor session created that commit or
     PR), the row is marked `forge_verified = true` and `status = 'merged'`.
   - If no matching row exists in the Agent Harbor session tables, the webhook event is **ignored**.
     General user commits or PRs created outside Agent Harbor are never inserted.

   The rules of the confirmation (badge milestone M3):
   - **Where deliveries arrive and how they are authenticated.** The forge confirmation rides on
     the deliveries the Agent Harbor GitHub App and GitLab integration already send to the chat
     webhook receivers ([External-Conversation-Routing.md](External-Conversation-Routing.md#webhook-receivers-network--us)):
     no separate endpoint or secret is registered. GitHub delivers every installation's events to
     the App's single URL `POST /api/v1/chat/github/webhook/{segment}`; the handler verifies the
     App-level `X-Hub-Signature-256` (`sha256=` HMAC-SHA256 of the raw body under the App's
     webhook secret) before it reads anything else, then resolves the install by the signed
     payload's `installation.id` (operator decision 2026-11-18). GitLab delivers to the hook the
     server registered for the install, `POST /api/v1/chat/gitlab/webhook/{install_id}/{secret}`
     (operator decision 2026-11-17, option (a)); the install resolves by both, then the delivery
     is verified against the hook's token: `webhook-signature` (`t=<ts>,v1=` HMAC-SHA256 of
     `t=<ts>.<body>`, at most 5 minutes old) or legacy `X-Gitlab-Token`. Every comparison is
     constant-time. A missing or wrong signature is refused with `401` and writes nothing; a
     delivery whose install does not resolve is a `404` that writes nothing; a body over 2 MiB is
     refused with `413` before the handler runs.
     On the real-hosted plane the installs are stored in the PostgreSQL relation
     `chat_org_installs` under the forced tenant floor
     ([External-Conversation-Routing.md](External-Conversation-Routing.md#hosted-storage)). Both
     routes are exempt from the tenant middleware, and each resolves its install through an
     id-keyed SECURITY DEFINER resolver
     ([Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#security-definer-resolvers)); the
     confirmation then runs on the badge service pool, which the real-hosted server opens at boot.
     A GitHub installation that several organizations' installs link resolves to each of them,
     and the delivery is processed once per install (operator decision 2026-11-18, "apply in each,
     rows decide"); by the matching rule below only the rows whose users' sessions produced or saw
     the merged head are confirmed, so an organization without such a row is untouched, and a
     repeat in any of them changes nothing.
   - **Repository.** Every remote the payload names for the request's repository (GitHub
     `repository.clone_url`, `ssh_url`, `html_url`, `git_url`, the base repository; GitLab
     `project.git_http_url`, `git_ssh_url`, `web_url`, the target project) is canonicalized as
     sessions canonicalize theirs (§1), so an SSH and an HTTPS spelling give one
     `repo_fingerprint`. The remotes must agree, and the repository must be on the install's
     forge host (the host of its `platform_base_url`, else `github.com` or `gitlab.com`), so a
     self-managed instance cannot speak for another host's repositories. The canonical remote is
     hashed at once: the repository name, its URLs and the request title are never stored or
     logged.
   - **Matching.** A row matches when its repository, forge and number are the event's (GitHub
     `number`, GitLab `iid`) and the merged head (`pull_request.head.sha`,
     `object_attributes.last_commit.id`) is a commit an Agent Harbor session of the row's user
     produced or last saw on the request: the row's `latest_head_sha`, or a commit of the
     user's commit ledger in that repository. A merge of a head no session of the user produced
     or saw is ignored, as is a merge whose payload is malformed. The event confirms every
     user's matching row (the forge's statement is about the request), and drops the
     materialized rollups of the users whose rows changed, in the same transaction.
   - **Merge time.** A confirmed row keeps the earliest of its own merge time and the forge's:
     GitHub's `pull_request.merged_at`, never later than the delivery's receipt; GitLab's
     payload carries none, so the receipt time.
   - **Replays.** Confirming a confirmed row changes nothing, so a repeated or redelivered event
     is idempotent; the install's delivery id is recorded after the ledger write, so a delivery
     whose ledger write failed (answered `500`) is processed again when the forge redelivers it.
   - **Answer.** A verified delivery is answered as the integration answers any other, whether
     or not a row matched, so a webhook cannot probe the ledger.
   - **`push` events** are not consumed: a commit row has no merge state to confirm, and nothing
     on the badge counts a confirmed commit.
   - **Ledger timing.** A merge observed in Git reaches the ledger like any attribution event: at
     recording ingest of the frames of the session that observed it, or when the owner's rollup is
     next materialized. The ledger rows a confirmation matches are written at recording ingest, when
     the session's attribution frames reach the server (`append` or `/finalize`, the opening of this
     section), not when a badge rollup is next materialized; so a merge delivered after the frames
     of the session that opened the request matches its row. A merge delivered before any session's
     frames named the request matches nothing and, by the rule above, is not kept for later. An
     `append` records the attribution events of its batch, retransmitted frames included, and
     `/finalize` those of the whole recording before the recording is marked finalized, so a commit
     and its patch id or message digest event that two batches separated are joined at the latest
     then. The writes are the ledger's own idempotent ones: re-ingesting frames changes no row, and
     the rows are those a replay of the same events would write. A failed ledger write answers the
     `append` or `/finalize` with `500` after the frames are stored, so the client's resend redoes
     it. A session of an organization that does not feed its owner's badge, because the owner hid it
     or because it opted out of badges (§ "Badge Scope Across Organizations"), is recorded under
     that organization: by the organization rule above its rows do not count while the organization
     stays hidden or opted out, and they count once the owner shows it again or the organization
     opts back in, which the uploaded frames could not give back later (they are not among the
     stored session events a materialization replays). Such an observation is kept as its
     organization's observation of the row and changes nothing for the others. Events that reach
     the server other than as recording frames (events the server records for a session it runs
     itself, such as its own Git capture of the session's workspace) are written when the owner's
     rollup is next materialized, which replays the owner's stored session events through the same
     writes.

---

## Analytics Store & Rollup Extensions (`ah-analytics`)

`crates/ah-analytics/src/store.rs` and `crates/ah-analytics/src/user_rollup.rs` are extended
with badge-specific derivations that plug into `MetricProcessor`:

| Metric Variant                | Record Kind   | Dimensions                                                         | Source Event                                   |
| ----------------------------- | ------------- | ------------------------------------------------------------------ | ---------------------------------------------- |
| `Metric::Tokens`              | `Counter`     | `direction` (`input`, `output`, `cached`), `model`, `agent_family` | `LlmRequest` / `TurnComplete`                  |
| `Metric::PreventedHalt`       | `Counter`     | `kind`                                                             | `PreventedHaltsDerivation`                     |
| `Metric::SessionCommits`      | `Counter`     | `repo_fingerprint`, `project_fingerprint`                          | `SessionGitCommitAttributed` (deduplicated)    |
| `Metric::SessionPullRequests` | `Counter`     | `repo_fingerprint`, `state` (`opened`, `merged`)                   | `SessionPullRequestAttributed` (deduplicated)  |
| `Metric::LinesAdded`          | `Counter`     | `repo_fingerprint`                                                 | `SessionGitCommitAttributed` (deduplicated)    |
| `Metric::LinesRemoved`        | `Counter`     | `repo_fingerprint`                                                 | `SessionGitCommitAttributed` (deduplicated)    |
| `Metric::DeepResearchBriefs`  | `Counter`     | `provider`                                                         | `SessionDeepResearchCompleted`                 |
| `Metric::WorkspaceInventory`  | `SamplePoint` | `repo_fingerprint`, `field` (`code_loc`, `doc_loc`, `tests`)       | `SessionRepoInventorySample` (latest per repo) |

`GitThroughputDerivation` (commits, lines, requests, inventory) and `DeepResearchDerivation`
(`crates/ah-analytics/src/badge.rs`) write these at the session tier. A derivation counts an
event only when its `session_id` is the session being replayed and its fingerprints (64
lowercase hex), commit id (40 or 64 lowercase hex) and, on a `SessionGitCommitPatchId`, patch id (64 lowercase hex), on a `SessionGitCommitMessageDigest`, message digest (64 lowercase hex) are well formed; any other attribution
frame — one recorded for another session, or carrying a raw name where a fingerprint belongs —
is ignored. The per-user ledger reads the same events under the same validation. Within a session, commits deduplicate on `(repo_fingerprint, commit_sha)` (the range
and the command trace may both record one), requests on `(repo_fingerprint, forge_kind,
pr_number, state)`, and briefs on `brief_id`; an `updated` request is recorded but not counted.
Cross-session deduplication is the ledger's (§2).

`UserBadgeRollup` in `crates/ah-analytics/src/user_rollup.rs` aggregates a user's sessions across
rolling time windows (`7d`, `30d`, `90d`) anchored at the rollup evaluation timestamp:

- **Rolling Windows**:
  - `7d`: `[now - 7 * 86_400s, now]`
  - `30d`: `[now - 30 * 86_400s, now]`
  - `90d`: `[now - 90 * 86_400s, now]`
- **Distinct Active Projects & Repos**:
  Count of distinct `project_fingerprint` and `repo_fingerprint` values with at least one
  Agent Harbor session or attributed commit in the 90-day window.
- **Tracked Code & Tests**:
  Sum of the latest `tracked_code_loc`, `tracked_doc_loc`, and `tracked_test_count` sample per
  distinct `repo_fingerprint` touched by the user's Agent Harbor sessions within the retention
  window. `GitThroughputDerivation` writes a `field=tests` sample only for a sample that carries
  a count, so a repository whose count was never reported has no `tests` sample, while a
  reported 0 is a sample of 0, and a later sample with no count leaves an earlier reported count
  in place. When no repository has a `tests` sample the test total is unknown, not 0, and is
  omitted. When some repositories have one and others do not, the test total sums those that
  have one and is **partial**: a lower bound, flagged as such in `telemetry-badge.json` and
  rendered with a `+` suffix on the card (§ "SVG Visual Layout Specification", Card 8). A total
  is exact (not partial) only when every repository counted has a `tests` sample.
- **What each window counts** (evaluated at `now`, the rollup evaluation timestamp):
  - events count by their own `timestamp`, so a session contributes to a window only what it
    recorded inside it, and nothing after `now` counts; tokens, prevented halts and
    deep-research briefs are the session-tier derivations' counters over those events;
  - **autonomous sessions** are the user's sessions with at least one event in the window
    whose status is still in progress (not terminal) or `completed`; a session that ended
    `failed`, `cancelled`, `stopped`, `finished` or `reclaimed` is not a run;
  - **agent families** are the display names of the agents (`Claude Code`, `Codex`, …) of the
    user's sessions with at least one event in the window;
  - **Git throughput** is the ledger's: commits by `first_observed_at` with their lines (after
    the rows the message rule folds are folded, §2 "Commits without a patch id"), requests
    opened by their earliest opening and merged by their earliest merge.
- The **retention window** of the tracked-size totals is the 90-day window. The active
  repository count takes the repositories of the user's attributed commits, of requests opened
  or merged, and of inventory samples in that window; the active project count takes the
  projects of attributed commits (only commit events carry a `project_fingerprint`).

---

## Privacy & Opt-In Controls

Public telemetry badges are **opt-in** (`enabled = false` by default for every user and
self-hosted installation), and every `visibility` flag defaults to `false`: a
category the user has not explicitly opted into is hidden. A user who never saved a
configuration has the default one.

### Badge Scope Across Organizations

A badge is **one user's**, and by default it aggregates the user's Agent Harbor sessions in
**every organization** they ran in: their ledger (§2) and rollup span organizations. Two
controls narrow it:

1. **Organization opt-out.** An organization can opt out of badges
   (`org_telemetry_badge_settings.badges_opt_out`, set by an administrator of that
   organization). None of its sessions then feeds any user's badge: their tokens, runs,
   recoveries, briefs and inventory are not replayed, and ledger rows counted under it do not
   count. The recording ingest still records its sessions' commits and requests in each
   owner's ledger under that organization, as it does for a hidden one (§2 "Ledger timing" and
   "Organization of a row"); so when the organization opts back in, the commits and requests
   its sessions made while it was opted out count. An
   organization without a setting takes part.
2. **Hidden organizations.** A user can hide chosen organizations from their own badge
   (`TelemetryBadgeConfig.hidden_org_ids`); a hidden organization is excluded from that user's
   badge exactly as an opted-out one is from every badge.

A session feeds a badge only when its organization (`sessions.org_id`) neither opted out nor
is hidden by the badge's owner. Changing an organization's opt-out deletes every
materialized rollup in the same transaction; saving a user's configuration (its hidden
organizations included) deletes that user's (§ "Rate Limiting & Pre-Computed
Materialization"). A materialization that read the opt-outs before such a change
committed reads them again after storing its rollup; when they moved, it deletes the row
and computes again, and never answers with what it computed under the old setting. After
an opt-out or a hide, the origin serves no badge computed before it, and a shared cache
may keep serving an earlier response for at most its `Cache-Control` lifetime
(`max-age` plus `stale-while-revalidate`, 65 minutes); a copy someone already downloaded
cannot be withdrawn. _Approved 2026-12-04 by ZK (badges M7: a rollup computed under a withdrawn policy is never served)._
The read after the store covers the owner's settings revision as well as the opt-outs,
since a hide is saved with the settings; a request whose three successive computations
each find the policy moved fails rather than serve any of them. _Approved 2026-12-06 by ZK
(badges M7: the settings revision and the three-attempt limit)._

The badge settings (the configuration endpoints, `ah profile badge` and the WebUI settings
page) show the user the **included-organizations list**: every organization their sessions
ran in or their ledger counts under, and every organization they hid, each marked as
included, hidden by the user, or opted out by the organization, with the option to hide or
show it. An opted-out organization cannot be shown by the user. Organization ids and names
appear only in this authenticated, owner-only list, never on the badge or in
`telemetry-badge.json`. On the hosted
platform the list is the owner's badge projection (below) and the organizations their ledger
names, plus those they hid; an organization the owner had sessions in and is no longer a
member of is marked as a former one (`former_member`), whatever its other marks. A
single-database deployment knows no memberships, so it marks none. _Approved 2026-12-06 by
ZK (badges M9: former memberships in the included-organizations list)._

On the hosted platform the badge relations (`user_telemetry_badge_configs`,
`badge_attributed_commits`, `badge_attributed_prs`, the per-organization observations
`badge_commit_org_observations` and `badge_pr_org_observations` (§2 "Organization of a row"),
the owner's badge projection `badge_owner_orgs`,
`badge_user_rollups` and `org_telemetry_badge_settings`) are user-scoped data that crosses tenants: one user's badge
spans organizations, and a public badge is resolved from a handle, not from a signed user.
Only the dedicated badge service path reads or writes them
([Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md), class B). To serve a badge there, the
service reads the owner's sessions in every organization the owner has had a session in
(recorded in the owner's badge projection while they are a member, and kept after they
leave), each in that organization's signed request transaction, and reads their events there;
the badge service role holds nothing on `sessions`, `tasks` or `session_events`. A former
member's sessions keep feeding their badge until the organization opts out or the owner hides
it (_Approved 2026-12-04 by ZK (badges M9: a former member's sessions keep feeding their badge)._). No attribution row grants a session read by itself.

The projection and the hosted reads (_Approved 2026-12-06 by ZK (badges M9: the
`badge_owner_orgs` projection and the hosted reads)._):

- The projection is `badge_owner_orgs` (`user_id`, `org_id`, `first_recorded_at`), keyed by
  owner and organization. `first_recorded_at` is when the badge service first recorded the
  organization for the owner (Unix seconds), not the start of a session: a session's stored
  start time has no one portable form, and nothing is counted by it. Rows are only inserted,
  never changed or deleted, so the badge service role holds `SELECT` and `INSERT` on it alone.
- The badge service records an organization when a materialization or the settings' list
  finds one of the owner's sessions there while `user_memberships` names it, and when the
  recording ingest records a session's commits or requests there while it does. A membership
  the projection lacks is read for this even when the organization opted out or the owner hid
  it (its sessions are not replayed), so leaving such an organization keeps it should it opt
  back in or be shown again.
- The service reads the owner's sessions in the organizations of the projection, those
  `user_memberships` names now, and those the owner's ledger rows or observations name. The
  migration's seed of the projection reads every organization an owner's tasks ran sessions in
  and every one their ledger names; on a hosted database it reads nothing, because forced row
  security admits no row of `sessions`, `tasks` or the ledger to the migration login, and the
  ledger's organizations cover what the badge already counts. An organization the owner left
  before the projection recorded it, and in which the ledger has no row of theirs, is not
  read.
- A single-database deployment lists an owner's sessions in every organization with no
  membership gate, so its former members' sessions count; it neither writes nor reads the
  projection, which its migration creates and seeds so both backends share one schema.

### Configuration Schema (`TelemetryBadgeConfig`)

Stored in `user_telemetry_badge_configs` (`ah-local-db`) and configurable via REST
(`GET`/`PUT /api/v1/user/telemetry-badge-config`), CLI (`ah profile badge`), and WebUI:

```json
{
  "enabled": true,
  "handle": "zah",
  "default_window": "7d",
  "default_theme": "dark",
  "require_forge_verified_commits": false,
  "visibility": {
    "expose_project_and_repo_counts": true,
    "expose_token_counts": true,
    "expose_token_breakdown": true,
    "expose_agent_families": true,
    "expose_autonomous_sessions": true,
    "expose_prevented_halts": true,
    "expose_deep_research": true,
    "expose_git_throughput": true,
    "expose_codebase_totals": true
  },
  "hidden_org_ids": ["6f1c2a9e-0b7d-4c55-9a43-2d8e7b1f0c3a"]
}
```

`require_forge_verified_commits` (default `false`) restricts the badge's request counters to
requests a forge webhook confirmed merged (§2 item 3): when it is on, a request no webhook
confirmed counts nowhere on the badge (neither opened nor merged, nor towards the active
repositories); saving it invalidates the materialized rollup like any other setting. A merge
observed in Git (§1 item 5) is not a forge verification: with the setting on, a request merged
only by that observation does not count.

`hidden_org_ids` lists the organizations the user hid from their badge (§ "Badge Scope
Across Organizations"); it defaults to empty and is stored sorted and without duplicates.

`handle` is 1 to 39 ASCII letters, digits, `-` and `_`, starting with a letter or digit (a
GitHub login fits), and is stored lowercase: `Zah` and `zah` are one handle, so no user can
hold a look-alike of another's badge address, and the handle is always one URL path segment.

### Privacy & Redaction Rules

1. **Default-Off Gate**:
   When `enabled == false` (or when `:handle` does not exist), `GET /badges/users/:handle/telemetry.svg`
   returns HTTP `404 Not Found` with an identical minimal "Telemetry badge unavailable" SVG body
   and `Cache-Control: public, max-age=60`, preventing account enumeration when a user keeps
   their badge disabled.
2. **Per-Category Masking**:
   If a user enables the badge (`enabled = true`) but disables a specific category (for example,
   `expose_git_throughput = false` or `expose_deep_research = false`), the server nulls that
   category in `telemetry-badge.json` (`null`, never a `0` that would read as a real count) and renders `— (private)` in the corresponding SVG card
   slot rather than leaking the underlying numbers.
   The cached / input / output split (`expose_token_breakdown`) is shown only when
   `expose_token_counts` is also on, because the split sums to the total it would otherwise
   reveal. Likewise `expose_codebase_totals` shows the tracked code, documentation and test
   totals (Card 8) but not how many repositories they span: a repository count belongs to
   `expose_project_and_repo_counts` alone.
3. **Zero Sensitive Metadata in SVG or JSON**:
   Neither the SVG endpoint nor `/api/v1/users/:handle/telemetry-badge.json` ever includes:
   - Repository names, URLs, or `repo_fingerprint` hashes
   - Project names, workspace paths, or `project_fingerprint` hashes
   - Commit SHAs, commit messages, commit message digests, patch ids, or branch names
   - Prompt text, model responses, or session IDs
   - Subscription account names, email addresses, or dollar costs
   - Organization names or ids (the included-organizations list is the owner's alone)
4. **Fingerprints Are Not Anonymous** (operator constraint, 2026-11-04):
   `project_fingerprint` and `repo_fingerprint` are unsalted SHA-256 digests of names an
   attacker can guess (a canonical remote such as `github.com/org/repo`), so hashing candidate
   names recovers a private repository's or project's name from its fingerprint. They are
   private data. Neither may appear in any public output or public endpoint: the badge SVG,
   `telemetry-badge.json`, response headers, error bodies, or the inputs of the `ETag` (which
   is derived only from the aggregate values and settings listed in § "HTTP Endpoints &
   Caching Contract", never from a fingerprint, so an `ETag` cannot confirm a guessed name).
   They serve only as deduplication and counting keys inside the authenticated analytics
   store and the per-user ledger (§2). A plan or implementation that would expose one publicly
   is out of scope until this rule is changed.
   The same holds for the other unsalted digests the ledger keys on: the blinded patch id and
   the commit message digest (§1; operator decision 2026-11-12). A common message such as
   `wip` or `Fix typo` is recovered by hashing it, so a message digest is never in any public
   output, response header, error body or `ETag` input either.
   A request's base branch name (`SessionPullRequestBaseBranch`, §1) is private data too: it is
   kept in the owner's session events, read only by the merge checks (the finalization's, and
   the daemon's periodic detector, ☐ planned), and never in any public output, response header,
   error body or `ETag` input, nor in a merge observation, `POST /api/v1/user/badge-observations`
   or the ledger.

---

## HTTP Endpoints & Caching Contract

### 1. `GET /badges/users/:handle/telemetry.svg`

Serves the rendered SVG card. Mounted on both the public/hosted router (`agent-harbor.com`) and
`ah-rest-server` (`/badges/users/:handle/telemetry.svg`).

**Query Parameters:**

| Parameter | Allowed Values     | Default                         | Effect                                                                |
| --------- | ------------------ | ------------------------------- | --------------------------------------------------------------------- |
| `window`  | `7d`, `30d`, `90d` | User's `default_window` (`7d`)  | Selects the primary highlighted window and badge title metadata       |
| `theme`   | `dark`, `light`    | User's `default_theme` (`dark`) | Selects the dark (`#0B0F19` slate) or light (`#F8FAFC` paper) palette |
| `compact` | `true`, `false`    | `false`                         | When `true`, renders a single-row 880×128 compact card                |

Any other value of a parameter is answered `400 Bad Request` before the handle is looked up,
so the refusal says nothing about the handle. On the full card `window` outlines the cards of
that window with the theme's accent (`7d`: Cards 1 and 5; `30d`: Cards 2, 3, 4 and 6; `90d`:
Cards 7 and 8) and is named in the document's `<title>` and `aria-label`; the compact card
shows that window alone: `LLM TOKENS (<window>)`, `AUTONOMOUS SESSIONS (<window>)`,
`GIT THROUGHPUT (<window>)` and Card 8, laid out as Row 1.

The handle is matched case-insensitively (handles are stored lowercase, § "Configuration
Schema"). A handle that is not well formed, a handle nobody holds and a disabled badge get
the same `404` (§ "Default-Off Gate"): one constant body per route, no `ETag`, and the same
headers otherwise; the JSON route's constant body is `{"error":"telemetry badge unavailable"}`.

**Response Headers (`200 OK`):**

```http
HTTP/1.1 200 OK
Content-Type: image/svg+xml; charset=utf-8
Cache-Control: public, max-age=300, stale-while-revalidate=3600
ETag: "ah-badge-v1-9c84b10e42f01a8b"
Vary: Accept-Encoding
Cross-Origin-Resource-Policy: cross-origin
X-Content-Type-Options: nosniff
Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'
```

- **Conditional Requests (`If-None-Match`)**:
  The `ETag` is computed deterministically over `(SCHEMA_VERSION, handle, window, theme, compact, rollup_bucket_5min, config_revision, metric_values)`. If the client or GitHub image proxy sends a matching `If-None-Match` header, the server returns `304 Not Modified` with an empty body in `< 1 ms`.
  Concretely the tag is `"ah-badge-v<SCHEMA_VERSION>-<h>"`, where `<h>` is the first 16
  hexadecimal digits of SHA-256 over those inputs, the metric values entering as the response
  body itself (the rendered SVG, or the JSON of §2, both already redacted), so a tag is a
  function of public values alone. `If-None-Match` is compared weakly against each listed tag
  and `*` matches (RFC 9110 §13.1.2). The JSON route carries a tag of the same form (without
  window, theme and layout) and the same caching headers.
- **Header address**: the `<host>` of the header subtitle is the server's configured public
  address (`public_base_url`, else the hosted canonical origin) without its scheme, and the
  subtitle shows the bare path when neither is configured. It is never taken from the
  request's `Host`, which the client chooses and an edge cache would then serve to everyone.
- **Rate Limiting & Pre-Computed Materialization**:
  The per-user badge rollup is materialized in memory and in `badge_user_rollups` at most once
  every 5 minutes (or invalidated when the user updates `TelemetryBadgeConfig`), so repeated
  unauthenticated hits to `/badges/users/:handle/telemetry.svg` never trigger per-request `.ahr`
  event replay.
  The rollup materialized during a 5-minute bucket is evaluated at the bucket's start
  (`floor(now / 300) * 300`), so every read within one bucket sees the same numbers. The
  `badge_user_rollups` row of a user records that bucket and the revision of the
  `TelemetryBadgeConfig` it was computed under (a counter that every save increments); a read
  in another bucket or under another revision recomputes it, and saving the configuration
  deletes the row in the same transaction as the save.

### 2. `GET /api/v1/users/:handle/telemetry-badge.json`

Returns the structured JSON backing the SVG badge (respecting the exact same `enabled` and
`visibility` redaction rules), allowing documentation sites, CLI tools, and integration tests to
inspect the numbers without scraping XML.

The tracked test total (§ "Tracked Code & Tests") is carried as two fields: `tests`, the
summed count, and `tests_partial`, a boolean that is `true` when some counted repositories have
no reported count (the total is then a lower bound) and `false` when every counted repository
reported one. When the total is unknown (no repository reported a count) both fields are absent;
`tests` is never `0` for an unknown total.

The body is `{schema_version, handle, default_window, evaluated_at, active_projects,
active_repos, windows: {"7d", "30d", "90d"}, codebase}`; each window carries `tokens_total`,
`tokens_cached`, `tokens_input`, `tokens_output`, `agent_families`, `autonomous_sessions`,
`prevented_halts`, `deep_research_briefs`, `deep_research_providers`, `commits`,
`lines_added`, `lines_removed`, `pull_requests_opened` and `pull_requests_merged`, and
`codebase` carries `code_loc`, `doc_loc`, `tests` and `tests_partial`. A category the user
keeps private is `null` (the whole `codebase` object for `expose_codebase_totals`), never `0`,
so a reader can tell a hidden category from an empty one. `evaluated_at` is the start of the
5-minute bucket the rollup was materialized in.

### 3. `GET /api/v1/user/telemetry-badge-config` & `PUT /api/v1/user/telemetry-badge-config`

Authenticated endpoints allowing the logged-in user to read and update their `TelemetryBadgeConfig`,
preview their live SVG, or immediately flush their materialized badge cache.
`GET` also returns the user's included-organizations list (§ "Badge Scope Across
Organizations"); `PUT` accepts `hidden_org_ids`. An organization administrator sets the
organization's opt-out through an authenticated organization-scoped endpoint of the same
milestone.

- Both answer `{...TelemetryBadgeConfig, revision, organizations, public_origin}`, where each
  organization is `{org_id, included, hidden, opted_out, former_member}` (`former_member`:
  the owner is no longer a member of it; a client reads an absent field as `false`;
  _Approved 2026-12-06 by ZK (badges M9: `former_member` in the REST answer)._) and `public_origin` is the server's
  public origin (`public_base_url`, else the hosted canonical origin) with its scheme and
  without a trailing `/`, or `null` when neither is configured: the origin the embed snippet
  names (§ "Embed Snippet"), so a client that reached the server at another address still
  prints the one the badge is published at. The badge is the signed-in principal's (on a
  single-user installation, the deployment owner's when the principal names no user); a
  multi-tenant request that names no user is refused with `403`.
- `PUT` replaces the whole configuration (an absent field takes its default). It refuses
  with `400` a handle that is not well formed, an enabled badge without a handle, and more
  than 256 hidden organizations or an id longer than 128 characters; a handle another user
  holds is `409`. An empty handle means none. `hidden_org_ids` is stored sorted and without
  duplicates.
- `PUT` carries the `revision` the client last read, and saves only while the stored
  configuration still has that revision; otherwise it is refused with `412` and nothing is
  saved, so a whole configuration read before another surface's save cannot undo that save
  (a hidden organization shown again, a disabled badge enabled again). Every saving client
  reads again after a `412`: the CLI re-applies its options to the fresh configuration once
  (they are changes, not a whole configuration), and the WebUI shows that the settings
  changed elsewhere and reloads them.
- `GET /api/v1/org/telemetry-badge-settings` answers `{"badges_opt_out": bool}` for the
  request's organization to any authenticated member; `PUT` with the same body sets it and is
  refused with `403` unless the caller is an administrator of that organization (role `owner`,
  `admin` or `platform_admin`, or a role granting the executor-management permission: the
  gate configuration changes use).

### 4. `POST /api/v1/user/badge-observations`

☐ Planned (badge milestone M6; the route is the operator's decision of 2026-11-19, option (a),
relayed by fm-mgr). The authenticated route by which a daemon delivers its periodic detector's
session-less merge observations (§2 item 2, "Session-less merge observations") to a badge
ledger on this server.

- **Caller**: a user credential (the `ah login` session or a user API key). A session-scoped
  recording token (`AhRecordingToken`) or an SDK token is refused with `403`, as is a
  multi-tenant request that names no user. On a single-user installation the principal is the
  local owner, as in §2 item 2 "Who the user is".
- **Body**: `{"observations": [ … ]}`, each observation an object with exactly
  `repo_fingerprint`, `forge_kind`, `pr_number`, `head_sha`, `evidence` and `timestamp`: at
  most 256 observations and 64 KiB; `repo_fingerprint` 64 lowercase hex characters, `head_sha` 40 or 64, `forge_kind` and `evidence` from their
  enumerations (§1 item 4), `pr_number` at least 1 (amended in M6, approved 2026-11-24 by operator, relayed by fm-mgr: a
  request number is never 0, §1 item 4), `timestamp` in Unix seconds. Unknown fields, and a
  malformed body or field, are refused with `400` and nothing is written.
- **Effect**: each observation goes through the update-only merge-observation rule of §2 item 2
  for the **caller's own rows only** (the row's user is the caller): it never inserts, never
  changes another user's row, keeps the earlier merge time, leaves `forge_verified`, the head
  and the organization as they are, and a repeat changes nothing. A `timestamp` later than the
  request's receipt counts as the receipt time. The caller's materialized rollup is dropped when
  a row changed. On the real-hosted plane the write runs on the badge service pool, as the forge
  confirmation does (§2 item 3).
- **Answer**: `204` whether or not a row changed. Logs carry the number of observations, never
  a fingerprint or a head.

---

## SVG Visual Layout Specification

The default full card is an `880×232` (`viewBox="0 0 880 232"`) self-contained SVG document using
only system monospace and sans-serif font stacks (`ui-sans-serif, system-ui, -apple-system, sans-serif`
and `ui-monospace, SFMono-Regular, monospace`) with zero external asset fetches:

1. **Header Bar (`y = 28..32`)**:
   - Status indicator dot (`#00F5D4` on dark, `#0284C7` on light)
   - Left title: `AGENT HARBOR LIVE TELEMETRY — @<handle>`
   - Right subtitle: `<P> projects · <R> repos · <host>/badges/users/<handle>/telemetry.svg`
2. **Row 1 (`y = 48`, 4 cards × `202×72`) — Agent Execution & LLM Telemetry**:
   - **Card 1 (`LLM TOKENS (7 DAYS)`)**: Total 7-day tokens formatted with compact SI units
     (e.g., `14.8B tokens`) and sub-label `<cached> cached · <in> in · <out> out`.
   - **Card 2 (`LLM TOKENS (30 DAYS)`)**: Total 30-day tokens (e.g., `68.4B tokens`) and
     sub-label listing active agent families observed in Agent Harbor sessions
     (e.g., `Claude · Codex · Gemini · Grok`).
   - **Card 3 (`AUTONOMOUS SESSIONS (30D)`)**: Completed + active Agent Harbor session count
     (e.g., `4,180 runs`) and sub-label `<N> anti-halting recoveries`.
   - **Card 4 (`WEB DEEP RESEARCH (30D)`)**: Completed deep research brief count
     (e.g., `640 briefs`) and sub-label of research providers used.
3. **Row 2 (`y = 132`, 4 cards × `202×76`) — Agent Harbor-Attributed Git Throughput**:
   - **Card 5 (`GIT THROUGHPUT (7 DAYS)`)**: `<C> commits` created by Agent Harbor sessions and
     sub-label `<PR> PRs · +<add> / -<del> LOC`.
   - **Card 6 (`GIT THROUGHPUT (30 DAYS)`)**: `<C> commits` created by Agent Harbor sessions and
     sub-label `<PR> PRs · +<add> / -<del> LOC`.
   - **Card 7 (`GIT THROUGHPUT (90 DAYS)`)**: `<C> commits` created by Agent Harbor sessions and
     sub-label `~<avg> commits/day sustained`.
   - **Card 8 (`TRACKED CODE & TESTS`)**: `<code_loc>+ LOC` across Agent Harbor-managed
     repositories and sub-label `<doc_loc> doc LOC · <tests> tests`. When the test total is
     partial (§ "Tracked Code & Tests") it is shown as a lower bound with a `+` after the number
     (for example `1,204+ tests`) and `telemetry-badge.json` sets `tests_partial: true`. When it
     is unknown the sub-label omits the test part (`<doc_loc> doc LOC`) and
     `telemetry-badge.json` carries no test total; neither shows `0 tests`.

Rendering rules: token and line counts use SI suffixes (`k`, `M`, `B`) with three significant
digits, truncated rather than rounded so a badge never overstates (`999,999` is `999k`), and
without trailing zeros; counts of things (runs, briefs, commits, requests, tests) are grouped by
thousands (`4,180`), with the singular noun for one. `<PR>` on Cards 5 and 6 is the requests
opened in the window. `<avg>` on Card 7 is the 90-day commit count divided by 90, rounded half
up. A sub-label longer than 34 characters (the longest the reference design sets) is cut with
an ellipsis; an empty agent-family or provider list shows `—`; providers show by name
(`ChatGPT Pro`, `Gemini Deep Research`, `Claude Research`, `Perplexity`). A private category
renders `— (private)` in each of its slots (value and sub-label); with
`expose_project_and_repo_counts` off the header subtitle shows the address alone. Every text
node and attribute is XML-escaped, the handle included. The light theme uses the dark theme's
roles on a `#F8FAFC` → `#E2E8F0` ground: white cards with `#E2E8F0` outlines, `#0F172A`
titles and values, and darker steps of the dark accents (`#0284C7`, `#0369A1`, `#4F46E5`,
`#DB2777`, `#059669`).

---

## CLI Surface (`ah profile badge`)

```bash
# Enable public badge and select visible categories
ah profile badge --enable \
  --handle zah \
  --window 7d \
  --theme dark \
  --show-token-counts --show-git-throughput

# Disable a specific metric category while keeping the badge live
ah profile badge --hide-deep-research

# Print the Markdown / HTML snippet for GitHub README embedding
ah profile badge --snippet

# Export a static SVG snapshot to disk (for offline fallback in repository assets)
ah profile badge --export docs/assets/zah-telemetry.svg

# List the included organizations; hide one, show it again
ah profile badge --orgs
ah profile badge --hide-org <org-id>
ah profile badge --show-org <org-id>
```

Every category of `visibility` has a `--show-<name>` and a `--hide-<name>` flag, `<name>`
being its `expose_<name>` key in kebab case (`--show-token-counts`, `--hide-deep-research`,
`--show-project-and-repo-counts`, …). Because `PUT` replaces the whole configuration (§3), the
command reads the settings, applies its flags and sends all of them back, and sends nothing
when its flags change nothing. It refuses, before saving anything, `--show-org` of an
organization that opted out (§ "Badge Scope Across Organizations"), an enabled badge without a
handle and a malformed handle. `--export` fetches the badge from its public route with the
owner's defaults and writes it atomically (a temporary file in the same directory renamed over
the path); a disabled badge exports nothing. The invocation reference, output format and every
flag are in [CLI/profile.md](CLI/profile.md).

### Embed Snippet

`ah profile badge --snippet` and the WebUI settings panel print one snippet. With `<U>` the
badge address `<origin>/badges/users/<handle>/telemetry.svg` — `<origin>` being the settings
response's `public_origin`, else the origin the client reached the server at (the CLI's server,
the WebUI's own page) — and every attribute value XML-escaped, it is exactly:

```html
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="<U>?theme=dark" />
  <source media="(prefers-color-scheme: light)" srcset="<U>?theme=light" />
  <img alt="Agent Harbor telemetry for @<handle>" src="<U>" />
</picture>
```

GitHub renders this `<picture>` element in a README and picks the source that matches the
reader's theme ([GitHub Docs: specifying the theme an image is shown to](https://docs.github.com/en/get-started/writing-on-github/getting-started-with-writing-and-formatting-on-github/basic-writing-and-formatting-syntax#specifying-the-theme-an-image-is-shown-to));
the `<img>` fallback names no theme, so the owner's default theme applies. Every element is
self-closed, so the snippet is also well-formed XML. `--snippet markdown` prints the plain
Markdown image `![Agent Harbor telemetry for @<handle>](<U>)` for renderers that do not accept
HTML. The snippet names the saved handle and needs one.

## WebUI Badge Settings

The WebUI user settings screen has a **Public Badge** tab with the badge configuration
(enabled, handle, default window and theme, forge-verified pull requests only, and one switch
per category, all off by default), saved with one `PUT` of the whole configuration and the
revision it was loaded at (§ 3); a `400` or `409` shows the server's reason. Below it:

- **Live preview**: when the saved badge is enabled, the dark and light renderings side by
  side, fetched from the public SVG route on the WebUI's own origin with the saved default
  window and a cache-busting query value that changes with every save (the route ignores
  unknown query parameters); before that, a note that the preview appears once the badge is
  enabled and saved, because the public route serves only the unavailable card for a disabled
  badge.
- **Embed snippet**: the snippet of § "Embed Snippet" for the saved handle, with a button that
  copies it to the clipboard in one click.
- **Included organizations**: the included-organizations list, each marked included, hidden
  or opted out by the organization, with a button that hides or shows it (saved with the
  configuration); an opted-out organization's button is disabled and says it cannot be shown.
  An organization the user is no longer a member of also says so, and that its sessions still
  count unless it is hidden or opts out. _Approved 2026-12-06 by ZK (badges M9: the WebUI
  marks a former membership)._
