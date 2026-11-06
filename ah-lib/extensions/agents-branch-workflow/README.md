# agents-branch-workflow — built-in practice

A built-in **branching-model** practice
([Enabled Practices → Branching practices](../../../specs/Enabled-Practices.md#branching-practices)).
It is disabled until selected, and it excludes `feature-branches`: a
repository has one branching model.

It tells the `implementation` and `reviewer` roles the mainline and agent
landing branch of each repository class, how a product repository's `agents`
branch is promoted to `dev` through a dated `agents-to-dev-<YYYY-MM-DD>`
branch, and that PR-gated branches land as merge commits only. The rules
restate the Metacraft
[branching policy](https://github.com/metacraft-labs/metacraft-dev-guidelines/blob/latest/policies/branching-policy.md)
and its
[promotion procedure](https://github.com/metacraft-labs/metacraft-dev-guidelines/blob/latest/policies/how-to-promote-agents-to-dev.md);
a test keeps them in agreement with the pinned snapshot in
`fixtures/metacraft-branching-policy/`.

## Options

| Option                            | Type     | Default  | Meaning                                                                                   |
| --------------------------------- | -------- | -------- | ----------------------------------------------------------------------------------------- |
| `repository-class`                | enum     | required | `product`, `specification`, `infrastructure` or `third-party-fork`.                       |
| `promotion-check-interval`        | duration | `30m`    | How often a product repository checks for work to promote (the schedule arrives later).   |
| `landing-branch`                  | string   | `agents` | Default milestone landing branch; set it to the mainline in a non-product repository.     |
| `publish-landing-branch-on-start` | bool     | `false`  | Commit and publish a newly assigned `:landing_branch:` before dispatching implementation. |

```sh
ah extensions enable agents-branch-workflow --scope repo
ah extensions options agents-branch-workflow --set repository-class=product --scope repo
```
