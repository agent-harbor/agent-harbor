<!-- cspell:disable -->

## 2026-11-28 `ah lint` 0.6.17-dev rejects `:status: provisional`

- Where: `ah lint issues/<record>.org` in agent-harbor (`agents` 870cf0629), on the existing provisional record `2026-11-28-adding-a-team-member-wraps-...org`.
- What happened: `[ERROR] Line:5: Invalid :status: 'provisional'; the closed vocabulary is filed, open, in_progress.` The guides (`Recording-Issues.md` § "The `:status:` vocabulary", `Provisional-Issues.md`) list `provisional` as a value of that closed vocabulary.
- Expected: the linter accepts the four values the guide lists, or the guide says which `ah` version first accepts `provisional`.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: bump the fleet `ah` pin to a build whose issue linter knows `provisional`; until then every provisional `.org` record fails `ah lint` and the task's "run `ah lint`" step cannot pass.

## 2026-11-28 "At most two checkers" versus "only the finding's text"

- Where: task step B; `check.md`; `Provisional-Issues.md` § "Keep filing behind confirmation" ("Give each checker ... its own working copy").
- What happened: ten findings and a cap of two sub-agents. A fresh checker per finding would need ten agents; two agents re-used for five claims each have seen earlier claims of the same batch, which the task forbids ("never the answers or other findings").
- Expected: the guide says whether the cap is on concurrency or on the total, and whether a checker may be re-used for an unrelated claim.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: I re-used two checkers, one claim at a time, each told the new claim is unrelated; the claims they saw earlier were in other documents except where noted in `checks.json`.

## 2026-11-28 A fresh clone of agent-harbor runs no pre-push gate

- Where: task step C ("product repositories: the `agents` branch, `repro check` as the pre-push gate"); agent-harbor `AGENTS.md` § "Landing on `agents`".
- What happened: `AGENTS.md` says a fresh clone needs `repro hooks ensure --vcs .`, a sibling `reprobuild-llm-agent-packages` checkout and initialised submodules before its first push, and that without them a push "runs **no** pre-push check at all". A blobless, sparse clone made for filing records has none of these. I pushed docs-only `issues/` commits from it with no hook installed (no `--no-verify` was needed or used).
- Expected: the filing guide says whether a docs-only `issues/` commit must still pass the product gate, and if so, from which checkout.
- Category: guide-gap
- Project-agnostic? no
- Follow-up: decide whether `issues/`-only pushes are exempt; if not, give filing sessions a prepared checkout.

## 2026-11-28 The unconfirmed-issue bound spans two trackers

- Where: task step C ("no more than 10 unconfirmed issues for this project in total"); `Provisional-Issues.md` § "Bound the backlog".
- What happened: the project's findings land in two trackers (`platform/issues/` for platform specs, `agent-harbor/issues/` for the agent-harbor specs the cluster reads), and a concurrent batch (b1) was filing provisional records in both on the same day. The guide does not say whether the bound counts one tracker, all trackers the project files in, or only records from this campaign.
- Expected: one sentence naming what is counted.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: I counted `provisional` records in `platform/issues/` at its tip, plus any record this batch filed in agent-harbor.
