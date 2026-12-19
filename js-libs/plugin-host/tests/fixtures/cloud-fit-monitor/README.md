# cloud-fit-monitor fixtures

<!-- cspell:words webkitgtk -->

Synthetic inputs for the cloud-fit monitor's tests
(`tests/cloud-fit-*.test.ts`; specs/Workspace-Cloud-Fit-Monitor.md § Record
format). Every name, path, host, URL and figure is made up. No real
repository, workspace or host is recorded here.

- `baseline-synthetic.json`: a workspace baseline in the
  `reprobuild-pm.cloud-fit-baseline.v1` format, with the fields the plugin
  maps. It has five repositories: a fully probed one (`alpha-service` in
  `/work/main`), one with bundle sizes only, from the workspace-root shell
  (`beta-lib`), one whose build failed under the cap (`gamma-app`), the same
  name in a second workspace (`alpha-service` in `/work/other`), and one
  malformed entry.
- `measurements.jsonl`: native `ah.cloud-fit.measurement.v1` records. There
  are two valid ones for `delta-docs` (a manual measurement, then a passive
  RunQuota update at a later commit) and six invalid ones (no figure, an
  `http:` URL, a URL with credentials, a future time, a negative figure, a
  commit that is not hex), followed by a line that is not JSON.
- `metrics.jsonl`: custom-metrics lines. Three cloud-fit lines form one
  `zeta-tool` record (the third has another provenance, so it forms a second
  record). One line belongs to another consumer and is ignored, and two
  cloud-fit lines are invalid.
- `runquota-export.ndjson`: rows as `runquota stats export --limit N` prints
  them, newest first. The newest row is an OOM kill, so the newest commit with
  a clean exit is `8888…`, at 980 MiB.
- `closures-synthetic.json`: an `ah.cloud-fit.closures.v1` document (the
  develop-set overlap). `main:alpha-service` (dev shell 990 MiB, sources
  200 MiB) lists `beta-lib`, `gamma-app`, `delta-docs` and `omega-new` as
  direct dependencies. All three recorded siblings share its 600 MiB
  toolchain (`glibc`, `gcc`, `nim`). `beta-lib` and `gamma-app` both carry
  the same 1500 MiB `rust`. `beta-lib` has `webkitgtk-2.44.1` at a second
  pin (390 MiB, against alpha's 380 MiB). Each has a different unversioned
  `source` path, which never counts as pin drift. `omega-new` has no
  closure. Sizes are whole MiB, so the expected figures can be checked by
  hand: `beta-lib` adds 1915 MiB on its own, `gamma-app` 1936 MiB, and both
  together 2351 MiB, because the shared `rust` is counted once.
