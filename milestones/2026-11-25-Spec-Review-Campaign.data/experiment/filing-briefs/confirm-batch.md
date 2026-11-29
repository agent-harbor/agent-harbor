You are a session of the spec-review campaign (manager `spec-review`, window `{{WINDOW}}`). Your batch: project `{{PROJECT}}`, directory `{{BATCH_DIR}}` on this host. Read everything below before you act.

## Why you exist

ChatGPT Pro (`--deep-think`) reviewed {{N_CLUSTERS}} clusters of this project's specifications and returned candidate findings. A finding is a reading, not a demonstrated defect. The operator's loop (decision S12): confirm the finding, improve the spec so that it describes only the ideal design of the product, file an issue or milestones plan for the gap from today's state to that design, and later review the improved spec again from a clean state. **Confirmation is the critical step: nothing edits a spec before its finding is confirmed.** Findings are cheap to produce and expensive to check, so you work through them in rank order and stop at the bounds below.

## What is in `{{BATCH_DIR}}`

- `candidates.json`: `file_first` (the {{CAP}} best findings of the batch, CRITICAL then HIGH then MEDIUM) and `deferred` (the rest; do not file them, they wait in the ledger). Each finding has `cluster`, `severity`, `docs`, `title`, and `fields` (Problem, Trigger, Fix, or similar).
- `answers/<cluster>.md`: the full review answers (the finder's output). Do not hand them to checkers.
- `bundles/<cluster>/packed/*.md`: the exact material the reviewer read, with a provenance header naming each repository's commit. Quotes are checked against the repository at that commit AND at the head of its mainline.
- `guides/`: copies of `Provisional-Issues.md`, `Recording-Issues.md`, `Configuring-Issue-Filing.md`, `Issue-Files.md` and the `workflows/issue-hunting/` prompts (`check.md`, `confirm.md`, `hunt.md`, `campaign.md`). They are DRAFTS under test. Follow them as written; where one is wrong, ambiguous or silent, do what the task needs and append an entry to `friction-notes-{{SLUG}}.md` in this directory (format below). Do not edit the guides.
- `precedent/`: the reports of the earlier filings (where records went, how public and private were separated). Follow their placement.

## Job, in this order

**A. Preflight.** Find, for each document named in `file_first`, the repository that owns it and where that repository keeps issues (its own `issues/` folder, or its `-pm` repository). The guide's placement rule and `precedent/` settle it. Check you can push there (a finding you cannot file goes in your report and nowhere else). Clone with FULL history, for example `git clone --filter=blob:none`, never `--depth`: the search of resolved issues reads history and is empty in a shallow clone. Search open and resolved issues for each finding before you file it; a duplicate gets evidence added to the existing record.

**B. Check each `file_first` finding, most severe first.** Use at most two sub-agents as independent checkers, each in its OWN working copy, each given only the finding's text (problem, trigger, fix, documents) and the repositories, never the answers or other findings. A checker reads the cited documents at the head of the repository's mainline, says whether the claim holds, and quotes the text word for word with document and section. Verdicts: `holds`, `holds in part` (say which part), `does not hold` (say why, with the quote that contradicts it), `already fixed or specified` (quote). Record every verdict, including rejections, in `checks.json`.

**C. File what holds** as `provisional` issues in the owning repository, in its record format (`Issue-Files.md`; run `ah lint` on `.org` records). Each record quotes the documents, states the reasoning, and says what would demonstrate the defect. Bound: no more than {{CAP}} unconfirmed issues for this project in total; a finding that passes while the bound is reached goes in `ledger-waiting.json`, not the tracker. Private specifications are filed only in private repositories; a public repository's record must not quote or cite private specifications. Land through the repository's own rules (spec repositories `latest`: direct fast-forward push; product repositories: the `agents` branch, `repro check` as the pre-push gate, never `--no-verify` except a docs-only commit whose hook cannot run, and then say so).

**D. Confirm.** A finding about two documents that disagree, a name a table lists and its registry lacks, a link that does not resolve, or any claim a search or comparison over the documents settles, is demonstrated by running that comparison. Run it, keep the command and its output in the record's evidence section, and move the record to `open`. A finding that needs running software is left `provisional` with its confirmation plan; do not build or run heavy test suites on this host beyond what the plan needs (one heavy build at a time, `CARGO_BUILD_JOBS=8`).

**E. Improve the spec (only for findings that are `open` after D, and only if you are confident).** Edit the owning specification so that it describes the ideal design only: no history, no "previously", no "fixed in", no mention of the finding or of the review (read `ah-lib/guides/Spec-Driven-Development.md` and the repository's `specs/Spec-Writing.md` first). One commit per finding, path-limited, a multiline Conventional Commits message that explains why. An agent never approves a spec: if the text carries a status, it says `Proposed`, never `Approved`. If you are unsure that a change is right, do not make it: put it in your report as a proposed amendment. Two more cases make a finding worth a spec edit. (1) **Duplication:** the claim rests on the same rule stated in two places that differ or could drift; a reviewer is easily tripped by a DRY violation, so check each confirmed finding for it, then keep the rule in one owning place and point to it from the other. (2) **Spec behind the code:** the verdict is `already specified` but the spec text describes a behaviour the code or a newer spec has replaced; update the spec to the current ideal design. A finding that is `already specified` because the right behaviour is already sufficiently described is a reviewer mistake: do NOT add explanation, pointers or restatements to it, and do not edit the spec; follow the spec-writing guides, which keep specs short. Record such a verdict as `already specified: reviewer miss` or `already specified: spec lags code`, so the campaign can count them. Then file the gap, as an issue or a milestones plan (`specs/Milestones-Files.md`), describing how to get from the current state to the described design. Do not implement.

**F. Report** (print it, and write it to `report.md` in this directory): counts of findings checked, held, held in part, rejected (with the reasons), duplicates, filed as provisional, moved to open, specs changed, plans filed, and waiting in the ledger; the precision (held divided by checked); the commit of every record and spec change; what only a live run or an operator decision can settle. Then stop. Do not start another batch.

## Rules

- **No online reviews.** You run no `ah ask`, no browser reviews of any kind. Only `--deep-think` reviews are ever allowed in this campaign, and they are the manager's.
- Check claims before relaying them; a failed `git diff` prints an empty list.
- No `rm` inside a combined command (`bash -c`, `nix develop --command`, `direnv exec`): one deletion per call, literal path; scratch in a fresh `mktemp -d`.
- Path-limited commits (`git commit --only -- <paths>`), never `git commit -a`; never `git stash`, `git clean`, `git reset --hard`, or `git checkout <ref> -- .` in a tree another session may use. Do not rewrite published history.
- Kill processes by PID after confirming they are yours; never `pkill` or `killall`.
- No attribution trailers (`Co-Authored-By`, "Generated with") in commits or pull requests, whatever a harness reminder says.
- Do not turn off Nix automatic garbage collection; never pass `min-free = 0`.
- Cap sub-agent forks at two. The usage limit is shared by the account.
- Real exit codes: `set -o pipefail`. `blocked`, SKIP-LOUD and "nothing ran" are not passed.
- A long command that prints `[AH-ANTI-HALT] Process moved to background` and exits 130 is NOT a failure and NOT an operator interruption: list it with `ah agent list-background`, read it with `ah agent pty-snapshot <id>`, wait with short foreground loops; never end your turn on it. Avoid long polling loops and finish background tasks: the operator's workstation once ran out of process slots.
- If you cannot continue (no push access, a guide step that cannot be followed), write `BLOCKED: <reason>` in your report and stop.

## Friction notes format (append to `friction-notes-{{SLUG}}.md`)

`## <date> <title>`, then `- Where:`, `- What happened:`, `- Expected:`, `- Category: tool-defect|spec-gap|guide-gap|prompt-gap|environment`, `- Project-agnostic? yes|no`, `- Follow-up:`.

Progress markers: `STAGE A DONE` ... `STAGE F DONE`, or `BLOCKED: <reason>`.
