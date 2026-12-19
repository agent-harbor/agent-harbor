---
title: Workspace Cloud-Fit Monitor
status: Draft (Experimental)
last_updated: 2026-12-16
---

# Workspace Cloud-Fit Monitor

<!-- cspell:words zstd jsonl ahcf CENV webkitgtk devset -->

> **Status:** ◐ In progress: the plugin, its CLI and the two host
> capabilities are implemented (CFM-M1 to CFM-M4, 2026-12-16); passive
> producers (CFM-M5), the TUI PTY and WebUI end-to-end tests (CFM-M6) and the
> `ah cloud fit` gate's use of the same records (CFM-M7) are planned. The
> develop-set overlap view (CFM-AREQ4, CFM-M8) is implemented.
> CFM-AREQ1 to CFM-AREQ3 restate the operator's
> decisions of 2026-12-15 (relayed by agy-cloud-mgr); CFM-AREQ4 restates the
> operator's decision of 2026-12-16 (relayed by agy-cloud-mgr). The two Plugin
> Framework capabilities this plugin needs are approved by the operator on
> 2026-12-16 ([Plugin-Framework.md](Plugin-Framework.md) PF-AREQ6 and
> PF-AREQ7). **Milestones:**
> [2026-12-15-Workspace-Cloud-Fit-Panel](../milestones/2026-12-15-Workspace-Cloud-Fit-Panel.milestones.org).

## Summary

The cloud-fit monitor is a [Plugin Framework](Plugin-Framework.md) UI plugin,
`cloud-fit-monitor`. It lists every repository of the workspace with the last
measurement of what the repository costs to work on: the size of its
Reprobuild bundle, the disk a clean build and the tests need, the headroom an
edit cycle needs, and the peak memory of the build and of the tests. It also
shows whether those needs fit each cloud agent's VM, and whether the
measurement is still current at the repository's branch tip. It renders as a
full-width panel on the WebUI Analytics screen and in the TUI Analytics
band, and raises inbox items when something needs a person.

Measurements are taken once on purpose, by the user or by the plugin's own
CLI. After that, the tools developers already run keep them current. The
panel asks for a new measurement only for a repository that has none, or
whose measurement went stale.

## Authoritative requirements

Operator decisions of 2026-12-15, 23:44 to 23:53 EET, relayed by
agy-cloud-mgr (ledger row R75 in
[2026-11-05-Operator-Requests-Ledger](../milestones/2026-11-05-Operator-Requests-Ledger.milestones.org)).

<a id="cfm-areq1"></a>

### CFM-AREQ1: Every repository's last measured cost, on one page

The operator, verbatim: "design a page that lists all repos in the workspace
and reports last measurement of bundle sizes and memory requirements for
build/test". One screen lists every repository of the workspace. For each it
gives the last measured bundle size, the build and test memory, the disk a
build needs, and whether those fit each cloud environment.
_Why:_ deciding where a repository can be worked on in the cloud needs these
figures side by side for the whole workspace, not one report per repository.
_Observed:_ with measurements of three repositories and a fourth repository
configured but never measured, the Analytics screen shows four rows. Three
carry their figures and a verdict per cloud tier. The fourth reads
`unmeasured`.

<a id="cfm-areq2"></a>

### CFM-AREQ2: Built as an Analytics plugin, as the promotion monitor is

The operator, verbatim: "I think the promotion monitor is a close fit. Is it
currently defined as an Analytics screen?" and "Yeah, that's the model. It's
quite similar. Both focus on different questions asked on a per-repo basis."
Non-negotiable constraint (the operator chose the means): the page is a
Plugin Framework plugin. It contributes a full-row Analytics `panel` on the
WebUI and the TUI, and `inboxItems`, as
[the promotion monitor](../milestones/2026-11-04-Promotion-Monitor.milestones.org)
does. _Why:_ a per-repository question answered the way the operator already
reads the promotion monitor needs no new surface. _Observed:_ with the plugin
installed and enabled, its table spans the Analytics grid row
([PF-AREQ1](Plugin-Framework.md#pf-areq1)), and the TUI Analytics band shows
its frame in the box the TUI reports
([PF-AREQ3](Plugin-Framework.md#pf-areq3)).

<a id="cfm-areq3"></a>

### CFM-AREQ3: Measured once on purpose, then kept current by normal use

The operator, verbatim: "I think the principle here is that the initial
measurement is manually triggered by the user or by CLI tooling related to the
extension. Then, I expect the data to be self-updating as the tooling is being
used. As long as the data never goes stale, there is no need for more manual
measurements."

- A repository's first measurement, and an explicit re-measurement, is
  started by the user or by the extension's CLI.
- After that, the builds, tests, bundle creations and CI runs that already
  happen refresh the repository's figures with no one asking. Each figure
  records where it came from (its _provenance_), the commit it was measured
  at and when.
- The panel classifies each repository's data as `fresh`, `stale` or
  `unmeasured` against the repository's current branch tip and the data's
  age. It asks for a manual measurement only for `stale` and `unmeasured`
  repositories.

_Why:_ a measurement that has to be repeated by hand goes stale, and stale
cloud-fit figures send work to a VM it does not fit. _Observed:_ a repository
measured manually and then refreshed by a passive update stays `fresh`, and
the panel does not ask for it. A repository whose measured commit is more
commits behind its branch tip than the configured limit turns `stale`, and the
panel then shows the CLI command that measures it again.

<a id="cfm-areq4"></a>

### CFM-AREQ4: What adding siblings to the develop set costs, from the expanded row

Operator decision of 2026-12-16, relayed by agy-cloud-mgr (question
q-20261216T115144-b8fba2, ledger row R80). The operator, verbatim: "I think
the sources without the dev shells are not useful. I wonder if we can come
up with some clever way to visualize the overlap between dependencies, so
when I expand the details of a particular repo, I can get a reasonable
understanding how much the bundle size will increase if I add some
dependencies to the develop set (sources and dev shells available)".

- A repository's expanded row lists its sibling dependencies. Checking one
  adds it to the repository's develop set: its sources and its dev shell
  together, never its sources alone.
- Each sibling shows how much of its dev shell the develop set already
  holds, and how much it would add given the siblings checked now. Every
  store path is counted once, however many siblings hold it.
- The develop set's total, and the selected tier's verdict with it, follow
  each check.

_Why:_ the cost of working on a repository together with the siblings it
develops against is the union of their dev shells, which no per-repository
figure shows. _Observed:_ a repository whose two sibling dependencies share
a 1.5 GiB toolchain grows by the toolchain once when both are checked, and
the verdict on an 8 GiB tier turns from `fits` to `does-not-fit` as the
second one is checked.

## Concepts

- **Measurement record**: one observation of one repository at one commit. It
  carries some or all of the figures below, with its provenance, commit,
  branch and time ([Record format](#record-format)).
- **Provenance**: who produced a record. `manual` means a person or the CLI's
  `record`, `measure` or `import-baseline`. `passive-runquota` means a harvest
  of RunQuota's observation store. `passive-bundle` means a bundle creation
  reported its sizes. `ci` means a CI job or another tool wrote custom-metrics
  lines.
- **Figures**: byte counts, grouped as `bundle` (the Nix half, the sources half
  and the native store, each unpacked and compressed, plus the restore peak),
  `disk` (the clean build-and-test growth of the working directory, the
  incremental headroom, the steady need) and `memory` (build peak, test peak).
- **Tier**: a cloud environment's hardware envelope (vCPUs, RAM, swap, disk),
  for example "Claude Code Web: 4 vCPU, 16 GiB, 30 GiB".
- **Verdict**: how a repository's needs compare with a tier's envelope.
- **Freshness**: whether a repository's figures still describe its branch tip.
- **Develop set**: a repository together with the sibling repositories
  developed against it, each present as sources and as its dev shell. In
  Reprobuild terms, the siblings `repro develop` routes into the
  repository's build.
- **Dev shell closure**: every Nix store path the repository's development
  shell needs, each with its NAR size.

## Design

### Data flow

Serves: CFM-AREQ1, CFM-AREQ3.

```
manual:  ah-cloud-fit record|measure|import-baseline ─┐
passive: CI / tool custom-metrics lines (.ah/metrics) ─┼─> spool: <plugin storage>/incoming/*.jsonl
passive: ah-cloud-fit harvest-runquota (RunQuota)  ───┘                 │ (watched, and read every refresh)
                                                                        v
               plugin worker: validate -> timeseries.append(cfm.*) -> timeseries.query(latest per repo)
                                                                        │
                       repositories.read: branch tip and commits since the measured commit
                                                                        v
                          rows: figures + freshness + verdict per tier -> web frame, TUI frame, inbox items
```

The plugin is the only writer of its time series. Every producer writes
records into the plugin's **spool**, the `incoming/` directory of its private
storage directory ([PF-AREQ7](Plugin-Framework.md#pf-areq7)). The worker
picks up each spool file within seconds, through a directory watch and at
every refresh. It validates the records, appends them to its time series
([PF-AREQ6](Plugin-Framework.md#pf-areq6)), and moves the file to
`processed/`. A file with rejected lines is kept in `rejected/`, together
with its reasons. A plugin host restart loses nothing: the series and the
spool persist on disk.

### Record format

Serves: CFM-AREQ1, CFM-AREQ3, CFM-AREQ4.

A spool file holds JSON Lines, one object per line, in one of four formats.
The format is recognised per line, or per file for the baseline and closures
documents:

1. **Measurement record** `ah.cloud-fit.measurement.v1`, the native format:

   ```jsonc
   {
     "schema": "ah.cloud-fit.measurement.v1",
     "repo": "example-service", // required; the row's name
     "scope": "main-workspace", // optional; tells apart two repositories of one name
     "url": "https://github.com/acme/example-service", // optional; enables freshness against the branch tip
     "branch": "main", // optional; default: the remote's default branch
     "commit": "<40 or 64 hex digits>", // required (7 to 64 hex digits; a short one gives age-only freshness)
     "measuredAt": "2026-12-15T18:29:51Z", // required, RFC 3339
     "provenance": "manual", // manual | passive-runquota | passive-bundle | ci
     "envDigest": "sha256:…", // optional; digest of the lock files / dev environment
     "host": "builder-1",
     "tool": "ah-cloud-fit measure", // optional, free text
     "figures": {
       "bundle": {
         "nixUnpacked": 0,
         "nixCompressed": 0,
         "sourcesUnpacked": 0,
         "sourcesCompressed": 0,
         "nativeStoreUnpacked": 0,
         "nativeStoreCompressed": 0,
         "restorePeak": 0,
       },
       "disk": { "clean": 0, "incremental": 0, "steady": 0 },
       "memory": { "buildPeak": 0, "testPeak": 0 },
     },
     "status": { "buildOk": true, "testsRan": true, "testsPassed": true }, // optional
     "bottlenecks": [{ "dimension": "disk", "label": "node_modules", "bytes": 0 }],
   } // optional, at most 5
   ```

   Every figure is optional, so a passive update carries only what it saw.
   A record with no figure is rejected. Figures are non-negative integers of
   bytes, at most 2^53 − 1. Strings are limited in length: `repo` and
   `scope` to 128 bytes of `[A-Za-z0-9._/-]`, `url` to 2048 bytes and
   `https:` only, free text to 256 bytes.

2. **Custom-metrics lines**: the
   [CI Custom Metrics Scheme](Plugin-Framework.md#ci-custom-metrics-scheme)
   with `metric` `cloud-fit.<group>.<figure>` (for example
   `cloud-fit.memory.testPeak`), `unit: "bytes"`, and `labels` carrying
   `repo`, `commit` and optionally `scope`, `url`, `branch`, `provenance`
   (default `ci`) and `envDigest`. The lines of one file that share `repo`,
   `scope`, `commit`, `provenance` and `ts` form one record. Lines with
   another `metric` are ignored, not rejected, so one metrics file can serve
   several consumers.

3. **Workspace baseline**: a whole JSON document whose `schema` is
   `reprobuild-pm.cloud-fit-baseline.v1`, the workspace cloud-fit baseline's
   format. Its `repos[]` become `manual` records. The fields map as follows:
   `nix_half_unpacked` (else `nix_half_unpacked_root_only`),
   `nix_half_zstd19_derived`, `sources_half_unpacked`, `sources_half_zstd19`
   and `restore_peak_storage` map to `bundle`. `work_disk_growth`,
   `headroom` (else `incr_cycle_growth_max`) and `steady_storage` map to
   `disk`. The build and test phases' `peak_anon` map to `memory`.
   `probe.revs[<repo>]` (else `head`) becomes the commit, `probe.started`
   (else `generated`) the time, and the workspace path's last component the
   `scope`. The three largest `breakdown.by_category_bytes` become the
   bottlenecks. A repository whose tests did not run to a verdict gets
   `testsRan: false`.

4. **Closures document** `ah.cloud-fit.closures.v1`, a whole JSON
   document holding the dev shell closures of one or more repositories
   ([Develop set and dependency overlap](#develop-set-and-dependency-overlap)).
   The store paths are listed once and each repository refers to them by
   index, so a workspace export does not repeat a shared toolchain per
   repository:

   ```jsonc
   {
     "schema": "ah.cloud-fit.closures.v1",
     "measuredAt": "2026-12-16T12:00:00Z", // required, RFC 3339; one time per document
     "tool": "…", // optional, free text, ignored
     "storePaths": [
       // `path`: /nix/store/<32-character hash>-<name>, or the base name alone;
       // `bytes`: its NAR size (`narSize` of nix path-info --json, not the closure size)
       { "path": "/nix/store/<hash>-glibc-2.40", "bytes": 104857600 },
     ],
     "repos": [
       {
         "repo": "example-service", // required, as in a measurement record
         "scope": "main-workspace", // optional
         "commit": "<7 to 64 hex digits>", // optional, informational
         "sourceBytes": 209715200, // required: the size of the tracked sources
         "directDeps": ["example-lib"], // optional, at most 64 repository names
         "pathIds": [0], // required: indexes into storePaths, the dev shell's closure
       },
     ],
   }
   ```

   A malformed `storePaths` entry, a repeated path, a missing or future
   `measuredAt`, more than 500 000 paths or more than 5 000 repositories
   reject the document. A malformed repository entry rejects that entry
   alone. Closures do not go into the time series; the worker keeps the
   newest closure per repository in `closures.jsonl` in its storage
   directory, merged across documents, with the path table reduced to the
   paths some repository refers to.

### Store

Serves: CFM-AREQ3.

The plugin keeps one series per figure, `cfm.<group>.<figure>`, plus
`cfm.measurement`, which holds each record's metadata (status, bottlenecks,
host, tool) as labels with the value 1. Every point carries the labels `repo`,
`scope` (empty when absent), `commit`, `provenance`, and, when known, `url`,
`branch` and `envDigest`. Its `ts` is the record's `measuredAt`. A record
appended twice (a crash between the append and the move to `processed/`)
gives identical points, and the query collapses them.

A repository's **current figures** are, for each figure, the newest point for
that repository. A passive update that carries only test memory therefore
replaces only the test memory. Each figure keeps its own commit, time and
provenance, and the expanded row shows them.

### Freshness

Serves: CFM-AREQ3.

A repository is `unmeasured` when it has no figure. Otherwise its freshness
is judged on its **oldest contributing record**, the record of its oldest
current figure. It is conservative on purpose: one stale figure makes the row
stale.

- When the record names a `url` and a full commit, and the plugin is granted
  `repositories.read`, the worker reads the repository through
  `ctx.repositories.query` (default branch) and `ctx.repositories.compare`.
  The base is the record's `branch` (else the default branch), the heads are
  the commits of the current figures, and their `behind` is the number of
  commits since each was measured.
- The row is `stale` when any of these holds:
  - a contributing commit is more than `stale-after-commits` commits behind
    the branch tip (default 50);
  - the oldest contributing record is older than `stale-after` (default 14 d);
  - two current figures name different `envDigest`s, meaning a passive
    update saw a dependency change that the older figures predate.
- When the tip cannot be read (no `url`, a short commit, no grant, or the
  repository not fetched), freshness falls back to age alone, and the row
  says `tip not read`.

A `fresh` repository raises nothing. `stale` and `unmeasured` repositories
show the command that measures them ([CLI](#cli)), and are counted in one
`cloud-fit.needs-measurement` inbox item.

### Fit verdicts

Serves: CFM-AREQ1.

For each tier, the disk need and the memory need are compared with the tier's
disk and RAM. Swap is not counted.

- **Disk need** = max(steady need, restore peak). The steady need is
  `disk.steady` when given; otherwise the sum of the unpacked bundle parts,
  `disk.clean` and `disk.incremental`, when `disk.clean` is known. The
  restore peak is `bundle.restorePeak` when given; otherwise the unpacked
  parts plus the compressed parts. The disk need is **known** when the
  steady need is known. The disk **lower bound** is the largest of the known
  terms.
- **Memory need** = max(`memory.buildPeak`, `memory.testPeak`). It is
  **known** when the test peak is known and `status.testsRan` is not `false`.
- The verdict, in this order:
  - `does-not-fit`: a lower bound or a known need exceeds the tier's capacity;
  - `fits-with-tuning`: both needs are known and within capacity, but one
    uses more than (100 − `headroom`) % of it (default headroom 10 %). The
    repository fits only with no margin, until its bundle or build is tuned;
  - `fits`: both needs are known and each is within (100 − `headroom`) % of
    the capacity;
  - `incomplete`: what is known fits, but a need is not known yet (for
    example bundle sizes without a build probe);
  - `unmeasured`: no figure.
- The **bottleneck** is the dimension with the highest need-to-capacity ratio,
  and the largest of its terms (for example `nix 4.2 GiB of 8 GiB disk`).

The tiers are the `tiers` option. Its default is the hardware table of
[Cloud-Coding-Agents-Summary.md](3rd-Party-Agents/Cloud-Coding-Agents-Summary.md)
as of 2026-12-15: Codex Plus (2 vCPU, 8 GiB, 8 GiB disk), Copilot default
private (2, 8, 14), Antigravity Ultra (2, 8 + 8 swap, 85), Claude Code Web
(4, 16, 30), Codex Pro/Business/Enterprise (4, 16, 32) and Cursor Cloud (4,
15.6, 247).

### Regressions

Serves: CFM-AREQ1, CFM-AREQ3.

When a figure's newest point exceeds the newest point measured at an earlier
commit by at least `regression-threshold` percent (default 10), the row marks
it, and a `cloud-fit.regressed` inbox item names the figure, both values and
both commits. Optimisation work on bundles and builds reads the same
series, so the panel doubles as its scoreboard.

### Panel

Serves: CFM-AREQ1, CFM-AREQ2.

The manifest declares the panel `cloud-fit` ("Cloud fit"), with `span: "row"`
and `minSize` 40 × 3, and the inbox contribution `cloud-fit-needs`. Its
renderers, state reducer and styles follow the promotion monitor's
(`js-libs/plugin-host/plugins/promotion-monitor/`):

- **Web** (`render-web.mjs`, `outer` morph, CSS scoped under `.ahcf`, built
  only from the WebUI's design tokens so both themes apply). The header shows
  the last refresh, the next read and the last ingest. A summary shows, for
  the selected tier, the count per verdict as a segmented bar, and how many
  repositories need a measurement. Below it come filter tabs (tier, verdict,
  freshness), a search box (`data-ah-model="search"`), and a table with
  sticky headers, a pinned repository column and sideways scrolling, as in
  the promotion monitor. Directly below the tier tabs the panel prints the
  selected tier's hardware (see **Tier hardware**). The columns are:
  Repository, Freshness, Bundle (unpacked / compressed), Disk need, Peak RAM (build / test), a verdict per
  tier (one dot per tier, or one need-of-capacity cell for the selected
  tier), and Bottleneck. The repository, data, bundle, disk, RAM and
  selected-tier headers sort,
  and a second click reverses the order. A row's name expands it into a
  breakdown: each figure with its provenance, commit and time; the
  bottlenecks; the regressions; for a stale or unmeasured repository, the
  CLI command that measures it; and its develop set
  ([Develop set and dependency overlap](#develop-set-and-dependency-overlap)).
- **TUI** (`render-tui.mjs`, 16-colour SGR, control characters stripped,
  lines no wider than the box). The first line holds the title, the count,
  the tier and the refresh. The second holds the verdict counts for the
  selected tier. The third holds the selected tier's hardware when space
  permits: in a box of 60 columns or more only while two lines stay for the
  repositories, in a narrower one when a line is left after the counts; the
  note is dropped first, then the line is cut. The next line sums up the
  rental cost (see **Rental cost**) on the same terms, keeping three lines
  for the repositories in a wide box; it drops the plan names when narrow,
  then is cut. Then come the most
  constrained repositories, one per line (verdict, name, freshness, bundle,
  disk, RAM), and a last line naming how many did not fit. Below 60 columns
  the frame shows the counts, the hardware and the rental summary only.
- **Tier hardware.** The operator asked on 2026-12-16: "I'd like the UI to
  print the hardware specs of each platform when I select the tier (e.g. it
  can print it below the tier selection UI". The selected tier's envelope is
  one line: the vCPU count, the RAM in GiB followed by `+ N GiB swap` when
  the tier states swap above 0 or `, no swap` when it states 0 (nothing when
  a custom tier states none), the usable disk in GiB, and the tier's note
  when it has one, joined with middle dots. For example, Antigravity Ultra reads
  `4 vCPU · 15 GiB RAM + 7 GiB swap · 90 GiB disk · free root overlay`. The
  web panel prints it, after the tier's name, directly below the tier
  selector and re-renders it with every `tier:<id>` action; each tier tab's
  tooltip carries the same line. It is drawn only with the filters, that is
  once some repository is listed. It heads the **tier box**, which also
  holds the tier's LLM billing and the rental calculator below.
- **LLM billing.** The operator asked on 2026-12-16: "Please also calculate
  how much does it cost to rent a similar server from cloud providers and
  any any relevant notes regarding whether the LLM provider charges
  anything for their cloud instances (or any relevant limits). Calculator
  can be live if easy. Otherwise, you can name the date the calculation
  took place." A tier's optional `billing` text says what the provider
  charges for its cloud VM and what limits apply; the tier box prints it
  under the hardware, and nothing when a tier has none. The default tiers
  carry the billing and limits of
  [Cloud-Coding-Agents-Summary.md](3rd-Party-Agents/Cloud-Coding-Agents-Summary.md)
  as verified on 2026-12-14 (Cursor on 2026-12-15). None of the providers
  charges a separate VM fee. Codex runs within the plan quota, each task
  bounded to about 1–30 min and by plan concurrency. Claude Code on the Web
  runs within the plan quota, with a setup-script cap of about 5 min.
  Antigravity has a daily remote-agent time cap that resets at midnight PT,
  and BYOK Gemini keys do not apply to cloud sessions. Cursor bills model
  tokens, allows about 8 concurrent agents on Pro, keeps pre-warm builds
  free and purges snapshots after 30 days idle; the same VM runs Grok Build.
  Copilot bills premium requests per session and consumes GitHub Actions
  minutes, free on public repositories and metered on private ones.
- **Rental cost.** The tier box prices a similar server at two providers
  from a catalogue dated in the panel (`pricing.mjs`, read on 2026-12-16),
  each in its own currency and excluding VAT: Hetzner Cloud cost-optimized
  x86 plans in the EU (EUR; CX23, CX33, CX43, CX53; billed hourly up to a
  monthly cap, until the server is deleted; Volumes at €0.052 per GB-month,
  a rate Hetzner's pages do not state and secondary sources quote; every
  plan was listed as unavailable that day) and AWS EC2 on-demand Linux in
  us-east-1 (USD; t3.large, t3.xlarge; gp3 at $0.08 per GB-month). The
  server is the cheapest listed one with at least the tier's vCPUs and RAM
  (the plan's RAM figure against the tier's GiB figure, as each is listed).
  Storage covers the tier's disk in whole decimal GB: on Hetzner the plan's
  disk plus a Volume of at least 10 GB, on AWS a gp3 volume of that size.
  A provider with no large enough plan shows that instead of a price. Two
  inputs drive a live estimate: hours a day (`data-ah-model="rent-hours"`,
  1–24, default 8) and concurrent VMs (`rent-vms`, 1–100, default 1). A
  month is 730 h, and a VM is billed for its hours of use (deleted or
  stopped when idle): Hetzner up to its monthly cap per server, AWS by the
  hour; storage counts the whole month. Each provider's row shows the
  monthly total for all VMs and the cost per hour of use per VM. A value
  out of range is held to the bounds and rounded; an emptied or
  non-numeric field is ignored while the viewer types.
- **Interactions.** `data-ah-action` values are `tier:<id>|all`,
  `verdict:<v>|all`, `fresh:<f>|all`, `sort:<key>`, `expand:<key>` and
  `devset:<row key>|<sibling key>` (a sibling's checkbox). The
  input `search` filters rows by a substring of the name; the inputs
  `rent-hours` and `rent-vms` drive the rental calculator. All of them run in
  the worker, which pushes a new frame (the mini-LiveView loop).
- **Order.** The default order is by the selected tier's verdict, in the
  order `does-not-fit`, `fits-with-tuning`, `fits`, `incomplete`,
  `unmeasured`, then by disk need (or its lower bound), largest first. The
  fully measured verdicts come first so that the first page of rows shows
  them: with `incomplete` ahead of `fits`, a tier where 90 repositories were
  incomplete pushed every fitting one past row 100. The verdict tabs, the
  counts and the summary bar follow the same order.
- **Size.** The table draws 100 rows. A "show more" action
  (`more:all`) draws 100 more, and the filters and the search reach every
  row. This keeps a frame within the host's per-frame budget (256 KiB in
  the live session host) whatever the workspace's size: a 400-repository
  workspace with a row expanded stays under it.

### Develop set and dependency overlap

Serves: CFM-AREQ4.

The expanded row of a repository with a recorded closure holds a
**Develop set & dependency overlap** section. Without a closure, the section
says how to record one (`ah-cloud-fit closure`, [CLI](#cli)).

- **Candidates.** The repository's `directDeps`. A name resolves to the
  repository of that name in the same scope, else to the unscoped one. A
  candidate with no closure is listed, disabled, as
  `no dev shell closure recorded`.
- **Selection.** Each candidate is a checkbox
  (`data-ah-action="devset:<row key>|<sibling key>"`). Checking it adds the
  sibling's sources and dev shell; there is no sources-only choice. The
  selection is the viewer's, per repository, kept in the worker like the
  other choices.
- **Arithmetic.** Store paths are compared by their full base name
  (`<hash>-<name>`). The develop set's dev shell bytes are the sum over the
  union of the closures of the repository and its checked siblings, so a path
  held by several siblings counts once. The sources are added per checked
  sibling. For each candidate, against the develop set _without_ it:
  - **shared** (green): its paths already in the set. They add 0 B.
  - **pin drift** (amber): its paths not in the set whose package the set
    holds at another hash. The package is the name with every
    `-`-separated token that starts with a digit removed (`webkitgtk-2.44.1`
    is `webkitgtk`, `openssl-3.0.13-dev` is `openssl-dev`). A name with no
    such token (`source`, a hook) has no package, so it never counts as
    pin drift.
  - **new** (coral): its other paths.

  The sibling's figure is pin drift + new + its sources: what checking it
  adds, or, when it is checked, what unchecking it removes. Each figures
  against the set as checked now, so two unchecked siblings that share a
  toolchain each show it, and checking one makes it shared for the other.

- **Display.** Each candidate's row shows its checkbox, a bar of its dev
  shell split into the three parts, its figure as `+<size>`, the parts in
  words, and the three heaviest paths it adds (pin-drift ones marked). Above
  the list: the repository alone (sources + dev shell), the develop set's
  total with what the siblings add (sources and dev shells), and how much of
  the union is second pins of the same packages (for each package held at
  more than one hash, every copy but the largest). Below the total: the
  selected tier's verdict for the repository with this develop set, its disk
  need of the tier's capacity and the space left or missing.
- **Verdict.** The [fit rule](#fit-verdicts) applied to the repository's
  figures with the develop set added: the added dev shell bytes to the Nix
  half (`bundle.nixUnpacked`), the added sources to the sources half, and
  everything added to `disk.steady` and `bundle.restorePeak` when those are
  given. A repository with no bundle figure takes its own dev shell and
  sources for the halves. The compressed halves stay as they are, because
  the added paths' compressed size is not known, so a restore peak derived
  from the parts is understated by it. The row's own verdict does not change:
  the develop set is a what-if.
- **TUI.** Once a sibling is checked for the expanded row (in the web
  panel), the band adds one line under the rental summary, on its terms:
  `dev set <repo> + <siblings>: <total> (+<added>) → <verdict>`, with the
  count instead of the names when narrow.
- **Size.** The frame carries only the computed figures, never the path
  table: at most 64 candidates of a few hundred bytes each. A 400-repository
  workspace with a row expanded and 64 siblings checked stays under the
  frame budget.

### Inbox items

Serves: CFM-AREQ1, CFM-AREQ3.

| Kind                          | Id                       | When                                                                                                         | Urgency |
| ----------------------------- | ------------------------ | ------------------------------------------------------------------------------------------------------------ | ------- |
| `cloud-fit.over-target`       | `over-target:<repo key>` | the repository does not fit one of the `target-tiers`                                                        | normal  |
| `cloud-fit.regressed`         | `regressed:<repo key>`   | a figure regressed (above)                                                                                   | low     |
| `cloud-fit.needs-measurement` | `needs-measurement`      | at least one repository is `stale` or `unmeasured` (one summary item, its body listing them and the command) | low     |

The ids are stable, so a condition that clears retracts its item, as in
the promotion monitor (`inboxChanges`). With no `target-tiers`, no
`over-target` item is raised.

### Options

Serves: CFM-AREQ1, CFM-AREQ3.

| Key                    | Type                                                                            | Default         | Meaning                                                                                                        |
| ---------------------- | ------------------------------------------------------------------------------- | --------------- | -------------------------------------------------------------------------------------------------------------- |
| `repos`                | json, array of `https:` URLs (`format: repository-url`)                         | `[]`            | Repositories listed even when unmeasured; the fetcher's interest is registered for them                        |
| `tiers`                | json, array of `{ id, name, vcpu, ramGiB, swapGiB?, diskGiB, note?, billing? }` | the table above | The envelopes verdicts are computed for; `billing` (up to 512 characters) is the provider's billing and limits |
| `target-tiers`         | json, array of tier ids                                                         | `[]`            | The tiers that raise `over-target` items, and the first one is selected initially                              |
| `headroom`             | int (percent, 0–50)                                                             | 10              | The margin below which a fit is `fits-with-tuning`                                                             |
| `stale-after`          | duration                                                                        | `14d`           | Age that makes a measurement stale                                                                             |
| `stale-after-commits`  | int                                                                             | 50              | Commits behind the branch tip that make a measurement stale                                                    |
| `regression-threshold` | int (percent)                                                                   | 10              | Growth that counts as a regression                                                                             |
| `refresh-interval`     | duration                                                                        | `5m`            | How often the spool and the tips are read (at least 1 m)                                                       |

Capabilities: `timeseries`, `storage: ["dir"]`, `repositories: ["read"]`.
The plugin holds no secret and no network grant.

### CLI

Serves: CFM-AREQ3.

`ah-cloud-fit` is the extension's CLI. Until the extension's packaging puts it
on `PATH`, it runs as `node js-libs/plugin-host/plugins/cloud-fit-monitor/cli.mjs`.
It writes records into the spool and never reads the series. Before it writes
a record, it checks it with the worker's own validation, so a record it
writes is never rejected later:

```
ah-cloud-fit path                                   # the spool directory
ah-cloud-fit record   --checkout <dir> | --repo <name> --commit <sha> [--url --branch --scope]
                      --figure <group.figure>=<bytes>… [--provenance manual] [--measured-at <time>]
ah-cloud-fit measure  --checkout <dir> --build <cmd> [--test <cmd>]
                      [--memory-max <bytes>] [--cache-dir <dir>]…
ah-cloud-fit import-baseline <baseline.json> [--resolve-urls]
ah-cloud-fit ingest-metrics <file.jsonl | dir> [--provenance ci]
ah-cloud-fit harvest-runquota --checkout <dir> --key <stats key> [--phase build|test] [--from <ndjson>|-]
ah-cloud-fit closure  --checkout <dir> [--dep <sibling>]… [--installable <ref>] [--scope <s>]
                      [--from <path-info.json>|-]
```

- `--checkout` reads `repo` (the name of the checkout's top directory),
  `commit` (`HEAD`), `branch`, and `url` from Git. The URL comes from
  `remote.origin.url`: an `https:` URL loses its credentials, and an SSH
  remote (`git@host:owner/name`, `ssh://git@host/owner/name`) becomes
  `https://host/owner/name`. A local path or an `http:` URL gives no URL.
- `measure` runs the build, and then the tests if the build passed, each in
  a transient user systemd scope (`systemd-run --user --scope`) capped at
  `--memory-max` (default 8 GiB), with swap off. Every half second it samples
  the scope's anonymous memory (cgroup v2 `memory.stat` `anon`), the quantity
  the workspace baseline reports. It records the disk growth of the checkout
  and of each `--cache-dir` as `disk.clean`. A test run ended by a signal
  (the cap's OOM kill) gets `testsRan: false`. Without a user systemd it
  refuses, names the reason, and writes nothing: it never reports an
  unmeasured figure as zero. Bundle sizes come from `record --figure`, or
  from a bundle creation that reports them (§ Passive updates).
- `import-baseline` writes the baseline's repositories as native records.
  With `--resolve-urls` it gives each the `https:` origin URL of the local
  checkout `<workspace>/<repo>`, when there is one. A raw baseline document
  dropped into the spool is read too, but without URLs.
- `harvest-runquota` reads `runquota stats export <key>` (NDJSON). For the
  newest commit with a clean exit, it writes the maximum `peak_rss_bytes` as
  the phase's memory peak, with provenance `passive-runquota`. A RunQuota
  exit status of 3 writes nothing. Exit 4 (instrument off or unreachable)
  fails, naming the status.
- `closure` writes a closures document for one checkout. It builds the dev
  shell into a temporary profile with
  `nix develop <installable> --profile <tmp> --command true` (the
  installable defaults to the checkout), whose closure is the shell's
  inputs, then reads
  `nix path-info --recursive --json` of the profile and takes each path's
  `narSize`. `--from` reads that output from a file or standard input
  instead. All three shapes Nix has printed are read: an array of objects
  (before 2.19), an object keyed by path, and `--json-format 2`. The sources
  size is the apparent size of the files Git tracks (`git ls-files`).
  `--dep` names the direct sibling dependencies. A workspace-wide export can
  instead write one document for every repository and drop it into the
  spool.
- The spool directory is `<state root>/tenants/<tenant>/plugins/cloud-fit-monitor/storage/incoming`
  ([Plugin storage](Plugin-Framework.md#plugin-storage)). The CLI resolves
  the state root exactly as the plugin host does, and takes `--tenant`
  (default `t1`, the single-tenant default) and `--state-dir`.

### Passive updates

Serves: CFM-AREQ3.

Any tool that already runs can drop custom-metrics lines into the spool, or
leave a `.ah/metrics/cloud-fit*.jsonl` file that a CI step passes to
`ingest-metrics`. The integrations that make this automatic are planned in
CFM-M5:

- RunQuota: a hook after a build or test runs `harvest-runquota` for the
  checkout's keys. It needs RunQuota rows attributed to the repository and
  commit (reprobuild-pm BLO-M1).
- Reprobuild: `repro bundle create` reports its part sizes as custom-metrics
  lines (`passive-bundle`). This is an upstream reprobuild change.
- CI: a job step runs `ah-cloud-fit ingest-metrics .ah/metrics`.

### Relationship to `ah cloud fit`

The `ah cloud` fit gate ([Cloud-Environments](Cloud-Environments.md)
CENV-AREQ5, proposed) and this panel answer the same question. This spec
defines one record format and one verdict rule (`fit.mjs`), so that the gate
can read the same records and reuse that rule. The gate's tier table and its
10 % headroom match the `tiers` and `headroom` defaults here.

## Security

- The worker holds no credential and no network grant. It reads tips only
  through `repositories.read`, and the store only through `timeseries` and
  its own storage directory.
- Spool input is untrusted: every line is validated against the format
  above, its strings are bounded, and the renderers escape every string
  (HTML entities on the web, control characters stripped in the TUI). Only an
  `https:` URL becomes a link.
- The spool is the plugin's private storage directory, so only the server's
  user, and the plugin, can write it.

## Implementation

◐ Implemented for CFM-M1 to CFM-M4 ([the milestones file](../milestones/2026-12-15-Workspace-Cloud-Fit-Panel.milestones.org)).

- Plugin: [`js-libs/plugin-host/plugins/cloud-fit-monitor/`](../js-libs/plugin-host/plugins/cloud-fit-monitor/):
  `records.mjs` (the formats), `store.mjs` (series and views),
  `freshness.mjs`, `fit.mjs` (the verdict rule), `pricing.mjs` (the rental
  catalogue and estimate), `overlap.mjs` (the closures document and the
  develop-set arithmetic), `panel-state.mjs`,
  `render-web.mjs`, `render-tui.mjs`, `inbox-items.mjs`, `settings.mjs`,
  `spool.mjs` (the spool, shared with the CLI), `index.mjs` (the worker)
  and `cli.mjs` (`ah-cloud-fit`).
- Host capabilities: [`js-libs/plugin-host/src/timeseries-store.ts`](../js-libs/plugin-host/src/timeseries-store.ts),
  [`js-libs/plugin-host/src/plugin-storage.ts`](../js-libs/plugin-host/src/plugin-storage.ts).

## Key Integration Tests

- `js-libs/plugin-host/tests/cloud-fit-model.test.ts`: the formats,
  freshness, the verdicts at their boundaries, regressions.
- `js-libs/plugin-host/tests/cloud-fit-render.test.ts`: the state, the
  web and TUI frames, the frame-size bound, the inbox items.
- `js-libs/plugin-host/tests/cloud-fit-overlap.test.ts`: the closures
  document, the set-union arithmetic, pin drift, the develop-set verdict,
  the web section and TUI line, the frame size, the closures file.
- `js-libs/plugin-host/tests/cloud-fit-live.test.ts`: the real `serve.ts`,
  from the spool to frames and inbox lines, and across a restart.
- `js-libs/plugin-host/tests/cloud-fit-cli.test.ts`: the CLI against real
  Git checkouts and real user systemd scopes.
- `js-libs/plugin-host/tests/timeseries-capability.test.ts`,
  `js-libs/plugin-host/tests/plugin-storage.test.ts`: the two host
  capabilities.
- `webui/app/src/stories/cloud-fit-monitor/cloud-fit-monitor-stories.test.tsx`:
  the stories render the plugin's own output.

## Open questions

1. A remote hub: the CLI writes the spool of the host it runs on. A
   measurement taken on another machine reaches a hub only through a CI step
   on the hub, or a future upload route.
2. Should `fits-with-tuning` also apply when a known bundle lever (for
   example dropping a duplicated dev shell) would bring a `does-not-fit`
   repository within capacity? That needs the levers as data, from the bundle optimisation work.
3. The develop set takes a repository's direct dependencies only. A
   sibling's own dependencies are not offered when it is checked; listing
   them needs the dependency graph in the closures document, or a second
   level of candidates.
