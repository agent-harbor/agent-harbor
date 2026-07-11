# GitHub Releases fixtures

Static snapshots of the GitHub Releases API responses for
`anthropics/claude-code` and `openai/codex`, used as deterministic input
for `scripts/discover-agent-versions.py` and its regression test
`scripts/test_discover_agent_versions.py`.

These fixtures are intentionally trimmed to the fields the discovery
script reads (`tag_name`, `published_at`, `draft`, `prerelease`) so they
stay reviewable in code review; the live API returns much more per
release.

The fixtures pin a reference "now" of `2026-07-11T00:00:00Z` (matched by
`--now` in the test).  Given the 60-day rolling window, the cutoff is
`2026-05-12T00:00:00Z`:

* `claude-code-releases.json`

  * Older than cutoff: `v2.1.100` (2026-04-15), `v2.1.120` (2026-05-01)
  * In window: `v2.1.137` (2026-06-05), `v2.1.143` (2026-06-20),
    `v2.1.180` (2026-07-01), `v2.1.201` (2026-07-08)
  * Filtered on other axes: `v2.2.0-draft` (draft: true),
    `v2.2.0-rc1` (prerelease: true)

* `codex-releases.json`

  * Older than cutoff: `rust-v0.125.0` (2026-04-20),
    `rust-v0.128.0` (2026-05-11)
  * In window: `rust-v0.130.0` (2026-06-01),
    `rust-v0.131.0` (2026-06-15), `rust-v0.132.0` (2026-07-05)

If you regenerate these fixtures from the real API, keep the trimmed
shape (dropping asset lists and other fields the script does not read)
so the diff of a refresh stays reviewable.
