## Branching: Feature Branches

This repository uses feature branches (the `feature-branches` practice):

- Make each change on its own short-lived feature branch, named for the change and cut from the current tip of the branch it will land on.
- Land it through review: open a pull request into that branch, and merge it only once it is approved and its required checks pass. Never push a change directly to the branch it lands on.
- Keep the feature branch current by merging the target branch into it. Do not rebase or force-push a branch that is under review.
- Keep one change per branch; split unrelated work into its own branch and pull request.
- Delete the feature branch once it has landed.
