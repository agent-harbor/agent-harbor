# feature-branches — built-in practice

A built-in **branching-model** practice
([Enabled Practices → Branching practices](../../../specs/Enabled-Practices.md#branching-practices)):
one named feature branch per change, landing through review. It is disabled
until selected, and it excludes `agents-branch-workflow`: a repository has one
branching model.

It tells the `implementation` and `reviewer` roles how to branch and land a
change. It declares only the `branching-model` slot's options:

| Option                            | Type   | Default | Meaning                                                                                   |
| --------------------------------- | ------ | ------- | ----------------------------------------------------------------------------------------- |
| `landing-branch`                  | string | none    | Default milestone landing branch: the branch reviewed changes merge into.                 |
| `publish-landing-branch-on-start` | bool   | `false` | Commit and publish a newly assigned `:landing_branch:` before dispatching implementation. |

```sh
ah extensions enable feature-branches --scope repo
ah extensions options feature-branches --set landing-branch=main --scope repo
```
