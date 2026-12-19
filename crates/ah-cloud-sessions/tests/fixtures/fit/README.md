# Fit fixtures

<!-- cspell:words monoproj -->

Synthetic inputs of `tests/fit.rs` and of `ah cloud fit` / `ah cloud env
apply`'s CLI tests (`specs/Cloud-Environments.md` § Fit). Every name and figure
is made up.

- `gate-baseline.json`: a `reprobuild-pm.cloud-fit-baseline.v1` baseline
  with one repository per gate outcome on Codex Plus (8 GiB disk, 8 GiB
  RAM): `small-svc` fits, `huge-mono` (project `monoproj`) needs 24 GiB of
  disk, `hungry-app` 12 GiB of RAM, `tight-lib` 7.5 GiB of disk (inside the
  10% headroom), and `partial-bundle` has bundle sizes only.
- `fit-mjs-verdicts.json` and `gate-fit-mjs-verdicts.json`: what the
  cloud-fit monitor's `fit.mjs` computes for the panel's
  `baseline-synthetic.json` and for `gate-baseline.json`, on each of its
  default tiers. Regenerate them with `gen-fit-mjs-verdicts.mjs` (usage in
  its header) whenever either side's rule or tier table changes.
