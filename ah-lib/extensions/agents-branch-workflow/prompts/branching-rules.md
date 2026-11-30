## Branching: The Agents Branch Workflow

This repository follows the agents branch workflow (the `agents-branch-workflow` practice). This repository's class is `${options.repository-class}`.

Every repository class has one **mainline**, the branch completed work is integrated into, and an **agent landing branch**, where you push completed work:

| Repository class   | Mainline                                                           | Agent landing branch |
| ------------------ | ------------------------------------------------------------------ | -------------------- |
| `product`          | `dev`                                                              | `agents`             |
| `specification`    | `latest`                                                           | the mainline         |
| `infrastructure`   | `live`                                                             | the mainline         |
| `third-party-fork` | the product-named branch (this practice's `landing-branch` option) | the mainline         |

- **Product repositories.** `stable` carries the last release and changes only by promotion from `dev`; never land work on it. Land features and fixes on `agents`, directly and often: push or merge your feature branch into it. Never open a pull request into `dev` for them. `agents` has no CI, so run the local gates (the pre-commit checks and the tests your change needs) before you push.
- **Other classes** have no `agents` branch: `agents` and `agents-to-dev-*` are forbidden branch names there. Land on the mainline. `live` is PR-gated: reach it through a short-lived branch and a pull request.
- **Promotion.** `agents` reaches `dev` through one `agents-to-dev-<YYYY-MM-DD>` stabilization branch, cut once from `agents` and named for its creation day in UTC, at most one at a time, and its single pull request into `dev`, where the full required checks run. Stabilization fixes are ordinary commits on that branch. After it lands, merge `dev` back into `agents`.
- **PR-gated branches** (`dev`, `stable`, `live`) land through a pull request as a merge commit only, once its required checks are green on a branch up to date with the mainline: `gh pr merge <N> --merge`, or `gh pr merge <N> --auto --merge` to arm it. Never squash or rebase-merge. Catch up by merging the mainline into your branch (`git merge origin/<mainline>`), never by rebasing reviewed work.
- **Direct-push branches** (`latest`, `agents`, `agents-to-dev-*`, a fork's product-named branch) land by a fast-forward push.
- **No bypass.** Never use `gh pr merge --admin`, never push directly to a PR-gated branch, and never force-push a shared branch. A push refused by branch protection means the target is wrong, not that a bypass is needed. A fast-forward push to a direct-push branch that is rejected because the branch moved means another change landed first: fetch, merge the branch into yours, run the gates again and push again.
