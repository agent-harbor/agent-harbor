# `repro.nim` imports stdlib package modules that moved to reprobuild-packages

|             |                                                                               |
| ----------- | ----------------------------------------------------------------------------- |
| Status      | open                                                                          |
| Recorded    | 2026-09-30                                                                    |
| Observed in | agent-harbor `agents` @ b637d71 (also `dev`); reprobuild `agents` @ e54db19b3 |
| Area        | `repro.nim` (the per-package `import repro_dsl_stdlib/packages/*` block)      |

## Observed

`repro.nim` imports each package it names in `uses:`, including:

```nim
import repro_dsl_stdlib/packages/prek
import repro_dsl_stdlib/packages/shfmt
```

reprobuild `agents` e54db19b3 moved `prek` and `shfmt` (among others) out of
its stdlib into the reprobuild-packages catalog
(`packages/interfaces/<name>`). With that reprobuild, those two imports are
`cannot open file` errors, and the recipe does not compile. agent-harbor does
not pin reprobuild, so this happens as soon as a developer or a CI job runs a
reprobuild that contains the move. Today that is `agents`; it will be `dev`
after reprobuild's next promotion.

The `uses:` lines `"prek >=0.3"` and `"shfmt >=3.12"` already name both tools.
A post-move reprobuild resolves such names from the reprobuild-packages
catalog without an import (`reprobuildPackagesInterfaceModule`), provided the
catalog is reachable. The catalog is reachable through `$REPROBUILD_PACKAGES_ROOT`,
a `reprobuild-packages` checkout beside the project or an ancestor, or one
beside the reprobuild checkout.

## Expected

The recipe compiles with the reprobuild its developers and CI actually run.
Dropping the imports today is not a fix on its own: with a pre-move
reprobuild (today's `dev`), the comment above the import block is right, and
the two tools would silently fall back to PATH.

Not specified. Proposed, landing together with reprobuild's promotion of the
move to `dev` (reprobuild-specs
`issues/2026-09-30-moving-a-package-out-of-the-stdlib-breaks-recipes-that-import-it.md`):

1. Remove the `prek` and `shfmt` imports, and add a line to the block's comment
   saying that a package defined in reprobuild-packages is reached through
   `uses:` and must not be imported.
2. Give every job that compiles this recipe the catalog: a `reprobuild-packages`
   entry pinned to an exact SHA in `.github/sibling-repos` for checkout-built
   jobs, and a flake input exported as `REPROBUILD_PACKAGES_ROOT` for Nix dev
   shells. These are the rules in reprobuild-specs `Provisioning-Contributions.md`,
   "Catalog Lookup And Provisioning".
3. Consider pinning reprobuild in `repro.lock`, so a change like this reaches
   agent-harbor by an explicit bump rather than by whichever engine is on PATH.
