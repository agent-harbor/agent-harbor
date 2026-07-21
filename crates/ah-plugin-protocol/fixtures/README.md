<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# Plugin Framework test fixtures

Shared, language-neutral test data for the Plugin Framework. Both the Rust core
(`crates/ah-plugin-protocol`, the consumer) and the JavaScript Plugin Host
(`js-libs/plugin-host`, the producer) read these exact files, so a contract
change shows up as a golden diff reviewed once, on both sides of every seam.

## Layout

```
fixtures/
  goldens/            # text-tier golden protocol packets (in git, diffable)
    hello.json
    hello_newer_minor.json
    panels_register.json
    panel_web_frame.json
    panel_tui_frame.json
    contribution_open.json
  plugins/            # scaffold for locally-materialized plugin corpora (generated)
  generate_corpus.mjs # deterministic seed+generator (generate-don't-store)
```

The shared JSON Schema these packets validate against lives one level up at
`../schemas/plugin-protocol.schema.json`.

## Tiering (per `specs/Public/Plugin-Framework.md` §Fixtures)

- **Text goldens live in git.** JSON packets, HTML fragments, DOM snapshots, and
  TUI cell-grid snapshots are text — diffable and reviewable. They are the T0/T1/T2
  substrate and are committed here. X0's own tests are entirely text-tier and
  depend on **no** external content.
- **Generate-don't-store for large corpora.** Where inputs are large but
  deterministic, commit a small **seed + generator** and materialize the corpus at
  test time instead of storing the artifact. `generate_corpus.mjs` is the seed
  demonstrator: `node generate_corpus.mjs <seed> <count>` prints a deterministic
  stream of schema-valid protocol packets. It is reproducible byte-for-byte from
  the seed, so the corpus never needs to enter git.
- **Large binaries via git-annex — DEFERRED.** The spec calls for annexing
  browser visual-regression images and any unavoidable large binary corpora
  (pointers in git, content on a remote, fetched on demand). git-annex is **not
  wired up in this milestone**: X0 is text-tier only and must not depend on
  annexed content. The pattern is established (this `fixtures/` layout + the
  seed+generator above); the annex remote configuration and the CI fetch-subset
  step are deferred to the browser/visual tier (X1's T2 browser snapshots and
  beyond). Until then, do not add large binaries here.
