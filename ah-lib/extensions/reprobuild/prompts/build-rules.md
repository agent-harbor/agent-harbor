## Build Tool: Reprobuild

This repository builds with Reprobuild (`repro`, the `reprobuild` practice):

- **Environment.** Work inside the repository's development environment: `repro shell` for an interactive shell, `repro exec -- <command>` to run one command in it. Do not install toolchains by hand or reach for another environment manager.
- **Build and tasks.** Build with `repro build`. `repro tasks` lists the repository's declared tasks; run one with `repro run <task>`.
- **Verification.** Verify a change with the repository's declared build, test and lint tasks before you report it done. Results from a toolchain outside the `repro` environment are not evidence.
- **Dependencies.** When the build needs a prerequisite, declare it in `repro.nim` as an edge of the build graph; do not build it from a shell script.
- **Diagnosis.** `repro health` diagnoses the environment; each failure names its remedy.
