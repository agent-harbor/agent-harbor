# reprobuild — built-in practice

A built-in **build-tool** practice
([Enabled Practices → The reprobuild practice](../../../specs/Enabled-Practices.md#the-reprobuild-practice)).
It is disabled until selected. It tells the `implementation`, `reviewer` and
`auditor` roles to enter the environment, build and verify with `repro`. It is
independent of the branching model; two build-tool practices in one scope are
a conflict.

```sh
ah extensions enable reprobuild --scope repo
```
