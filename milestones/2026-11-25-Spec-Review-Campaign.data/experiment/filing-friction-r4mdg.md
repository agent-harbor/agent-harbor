<!-- cspell:disable -->

## 2026-11-29 The archive search is unusable in the blobless clone the prompt prescribes

- Where: task prompt Stage A ("Clone with FULL history, for example `git clone --filter=blob:none`") with Recording-Issues.md § "Searching the archive" (`git log -S`).
- What happened: in a `--filter=blob:none` clone of metacraft-pm (2003 commits), a loop of 13 `git log -i -S<term> -- issues` searches did not finish in 120 s: every commit's blobs are fetched lazily, one round trip at a time. Checker B hit "unable to read <blob>" from `git log -S` in its local re-clone of the blobless clone. I searched instead the open records and the last version of each of the 107 records deleted from `issues/` (`git log --diff-filter=D --name-only`, then `git show <c>^:<path>`), which needs only 107 blobs.
- Expected: the guide names a search that works in the clone it prescribes, or the prompt says to fetch the blobs of `issues/` first (`git rev-list --objects --all -- issues | git cat-file --batch-check` with `--missing=print`, or a full clone of the small pm repository).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: state the deleted-records search as the archive search for blobless clones, or require a full clone of the tracker repository.

## 2026-11-29 The provisional bound was full before the batch, so only comparison-demonstrated findings could be filed

- Where: task prompt Stage C bound; Provisional-Issues.md § "Keep filing behind confirmation".
- What happened: metacraft-pm already held 10 `provisional` records observed in metacraft-dev-guidelines. All three findings I filed were demonstrated by comparing texts and filed `open`, which the bound does not count; the one finding that needs a test (org-wide token) went to the ledger. Same as round 2.
- Expected: either the bound counts what this campaign files, or the prompt says plainly that comparison-demonstrated findings bypass it.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: the manager decides whether the ten older provisional records should be confirmed or closed before the next round.

## 2026-11-29 metacraft-dev-guidelines' own gates need tools its tree does not provide

- Where: metacraft-dev-guidelines `Justfile` `check-links` / `check-markdown`.
- What happened: the repository has no flake; `lychee` and `markdownlint-cli2` are not on PATH. I ran `check-links` under `nix shell nixpkgs#lychee` (0 in-repo broken, exit 0) and markdownlint from metacraft-pm's dev shell: 225 MD060 findings, the same count round 2 measured on the untouched tree; none in the lines I changed.
- Expected: the repository pins its gate tools (a flake or a repro.nim), and the markdownlint version that produces the 225 MD060 findings is either pinned to the old one or the tables reformatted.
- Category: environment
- Project-agnostic? no
- Follow-up: dev-guidelines owner.

## 2026-11-29 Stage C names `ah lint` for `.org` records; the tracker uses Markdown records

- Where: task prompt Stage C; guides/Issue-Files.md.
- What happened: metacraft-pm records are Markdown (`| | |` header table), per precedent; `ah lint` does not apply. I used markdownlint-cli2 from metacraft-pm's dev shell instead (new records add no findings).
- Expected: the prompt names the lint for the tracker's own format.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none needed beyond wording.
