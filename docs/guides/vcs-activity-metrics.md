# VCS Activity Metrics in Prometheus and Grafana

<!-- cspell:words promtool numstat mailmap otlp dedup openpgp signingkey -->

The Agent Harbor daemon keeps a mirror of every remote of your repositories.
With **VCS activity metrics** turned on, it counts from those mirrors, for
every author and repository, the commits and the lines added, removed and
edited per file type over the last 7, 30 and 90 days of authored dates. The
counts are gauges shaped so that a Grafana panel needs one `max` and one
`sum`.

Both counting and export are **off by default**. The counts name your
repositories and the people who commit to them, so nothing leaves the
machine until you turn export on in your own configuration file.

## Turning it on

The keys are read only from the system and user configuration files (for
example `~/.config/agent-harbor/config.toml`), never from a repository's or a
workspace's file:

```toml
[vcs-activity-metrics]
enabled = true          # count (the local `ah vcs-activity` report)
export = ["otlp"]       # send the series to the daemon's OTLP exporter
```

`export = ["otlp"]` uses the exporter the daemon already runs for its own
`[telemetry.otel]` table; with no such table the counts stay local. Restart
the daemon after changing the section.

| Key                  | Default  | Meaning                                                                                         |
| -------------------- | -------- | ----------------------------------------------------------------------------------------------- |
| `enabled`            | `false`  | Count at all.                                                                                   |
| `export`             | `[]`     | Where the series go: `otlp`.                                                                    |
| `include-repos`      | `["**"]` | Repositories counted, as globs over `host/path` (`github.com/acme/*`).                          |
| `exclude-repos`      | `[]`     | Repositories never counted.                                                                     |
| `include-authors`    | `["*"]`  | Author labels exported, as globs (`*` matches any characters).                                  |
| `exclude-authors`    | `[]`     | Author labels never exported. Their changes still count as theirs, not as another author's.     |
| `unresolved-authors` | `email`  | How an author is labelled: `email`, `other` (one `_unresolved` label) or `drop` (not exported). |
| `max-series`         | `20000`  | The most per-author series exported (below).                                                    |
| `refresh-interval`   | `60s`    | How often unchanged series are sent again (at least `5s`, below `5m`).                          |

Check what the daemon computed, and what it would export, locally:

```sh
ah vcs-activity show --window 30d --by repo,author
ah vcs-activity show --format json
ah vcs-activity status
```

## Authors

One person often commits from several addresses. List the addresses and
keys that identify a person, and their changes count under one `author`
label, the key you choose:

```toml
[vcs-activity-metrics.authors.alice]
display-name = "Alice"
emails = ["alice@work.example", "alice@home.example"]
ssh-keys = ["SHA256:6ETA5mcqxLoF4kKOUNva6H7SW823AcZ12RHaN/D3kKM"]
openpgp-keys = ["98495F57B1A58A5CEECCCA7379382D0B41C919BA"]
forge-accounts = ["github:12345"]
```

- A commit is attributed by its signing key first (SSH, then OpenPGP), then
  by a forge account read from a GitHub or GitLab no-reply address
  (`12345+alice@users.noreply.github.com` is `github:12345`), then by its
  email after the repository's `.mailmap`. A commit whose key and email name
  two different authors counts for the key's author, and is counted in
  `ah_vcs_activity_identity_conflicts`.
- Signatures are read from the commit, not verified: no `gpg` or
  `ssh-keygen` runs. A key in a commit is a claim, like an email.
- Your own global `user.email` and `user.signingkey` are the author `self`
  unless one of your configured authors names them.
- An author key is 1 to 64 characters of `a-z`, `0-9`, `.`, `_` and `-`.
  The tables are read from your user file (or the system file) only, never
  from a repository.

The same registry can be edited from the command line. Configured authors
win over these:

```sh
ah vcs-activity authors add bob --display-name Bob --email bob@example.com
ah vcs-activity authors link bob --ssh-key SHA256:...
ah vcs-activity authors unlink --email bob@example.com
ah vcs-activity authors list
ah vcs-activity authors conflicts
```

### Importing authors from GitHub and GitLab

Off by default. With the import on, the daemon asks github.com and
gitlab.com who the authors it cannot resolve are. It also asks which public
keys the known accounts sign with:

```toml
[vcs-activity-metrics]
enabled = true
forge-import = true
# Optional. Without a token the import is unauthenticated: public repositories
# and public keys only, and your own emails are not read.
forge-import-github-token-file = "~/.config/agent-harbor/github-import-token"
# or forge-import-github-token-env = "MY_GITHUB_IMPORT_TOKEN"
```

- An email no author has gains the GitHub account of a commit that carries
  it, or the GitLab user whose public email it is. A new author is created
  under the account's login, unless one of your authors already lists that
  account in `forge-accounts`.
- Every known account's public SSH and GPG signing keys are added to its
  author, so signed commits from other addresses count for the same person.
- With a token, your own verified emails are added to the author who owns
  your account. On GitHub that needs the `user:email` scope; on GitLab,
  `read_user`.
- The token is a dedicated one that you put in a file or a variable. The
  daemon never reads the `gh` or `glab` token, and it sends no token for
  public keys.
- What the import adds ranks below everything else: it never changes an
  author you configured or linked with `ah vcs-activity authors`.
- Each run sends at most `forge-import-max-requests` (100) requests to each
  forge, and it stops when the forge reports that its rate limit is used up.
  Your own account and the keys are asked about once a day. A new email is
  asked about when it first appears, and an email with no account is asked
  about again after 30 days.

## The series

| Prometheus name                               | Labels                                            | Value                                                                          |
| --------------------------------------------- | ------------------------------------------------- | ------------------------------------------------------------------------------ |
| `ah_vcs_author_commits`                       | `repo`, `author`, `window`                        | Non-merge changes authored in the window                                       |
| `ah_vcs_author_lines`                         | `repo`, `author`, `file_type`, `change`, `window` | Lines of those changes; `change` is `added`, `removed` or `edited`             |
| `ah_vcs_author_merges`                        | `repo`, `author`, `window`                        | Merge commits authored in the window                                           |
| `ah_vcs_activity_info`                        | `file_type_map`, `counting_rules`                 | `1`; the versions of the file-type map and the counting rules                  |
| `ah_vcs_activity_pending_commits`             | `reason`                                          | Commits not yet counted; non-zero means the other values are lower bounds      |
| `ah_vcs_activity_skipped_commits`             | `reason`                                          | Commits counted without lines (`diff_too_large`) or not at all (`future_date`) |
| `ah_vcs_activity_identity_conflicts`          | none                                              | Commits whose identity features named two authors                              |
| `ah_vcs_activity_series_dropped`              | none                                              | Series left out because of `max-series`                                        |
| `ah_vcs_activity_last_pass_timestamp_seconds` | none                                              | Unix time of the last computation                                              |

`window` is `7d`, `30d` or `90d`. A rebased, cherry-picked or forked copy of a
change is counted once by each daemon, so every change is in exactly one
series per window.
`added + edited` and `removed + edited` are what `git diff --numstat` reports:
an `edited` line is one replaced in place.

`file_type` names a language or format by the file's name or extension
(`rust`, `markdown`, `yaml`, `build`, ..., `other`), except for four classes
that come first, in this order:

1. `vendored`: a path with a `vendor`, `third_party`, `third-party`,
   `node_modules` or `.yarn` directory, or marked `linguist-vendored` in
   `.gitattributes`.
2. `generated`: a path marked `linguist-generated`, or a file named
   `*.min.js`, `*.min.css`, `*.pb.go`, `*_pb2.py`, `*.g.dart`, `*.snap` (test
   snapshots) or `*.designer.cs` (Visual Studio designer code).
3. `lockfile`: a dependency lock file such as `Cargo.lock`,
   `package-lock.json` or `go.sum`.
4. `documentation`: a path marked `linguist-documentation` in
   `.gitattributes`, for example `docs/** linguist-documentation`. Only the
   attribute counts; no directory or file name is documentation by itself.

The attributes are read from each commit's own `.gitattributes`, as
[GitHub Linguist](https://github.com/github-linguist/linguist/blob/main/docs/overrides.md)
reads them. A path is in the first class it belongs to, so a minified file
under a documentation directory is `generated`. Filter out what nobody wrote
by hand with `file_type!~"generated|vendored|lockfile"`; documentation stays
in, and `file_type!~"generated|vendored|lockfile|documentation"` leaves only
code and configuration. When the classification rules change, the
`file_type_map` label of `ah_vcs_activity_info` changes and every commit is
counted again.

Over OTLP the instruments are named with dots (`ah.vcs.author.commits`);
a Prometheus that receives OTLP
(<https://prometheus.io/docs/guides/opentelemetry/>) names them as in the
table, and maps the daemon's `service.instance.id`, a stable id of the
machine and user, to the `instance` label.

These are gauges, not counters: `rate()` and `increase()` do not apply. The
`7d` series graphed over time is a seven-day moving total.

## Recording rules

Two machines that mirror the same repository export the same values (or one
exports a lower bound, when it is a fetch behind), each under its own
`instance`. `max without (instance, job)` removes the duplicates, and a `sum`
over any label of the result is a total, among daemons that mirror the same
remotes and name authors alike
([VCS-Activity-Metrics.md § Grafana recipes](../../specs/VCS-Activity-Metrics.md#grafana)).
The rules in
[`vcs-activity/recording-rules.yaml`](vcs-activity/recording-rules.yaml) do
that once, so each panel is a lookup:

| Rule                              | Meaning                                          |
| --------------------------------- | ------------------------------------------------ |
| `ah_vcs:author_commits:dedup`     | `ah_vcs_author_commits`, one value per series    |
| `ah_vcs:author_lines:dedup`       | `ah_vcs_author_lines`, one value per series      |
| `ah_vcs:author_lines_by_type:sum` | Lines per author, file type, change kind, window |

Add the file to `rule_files:` in `prometheus.yml`. Some queries:

```promql
# Commits per author in the last 30 days, every repository
sum by (author) (ah_vcs:author_commits:dedup{window="30d"})

# Lines per file type for one author, numstat-style "added" (added + edited)
sum by (file_type) (ah_vcs:author_lines_by_type:sum{window="30d", author="alice@example.com", change=~"added|edited"})

# Hand-written lines per repository in the last 7 days
sum by (repo) (ah_vcs:author_lines:dedup{window="7d", file_type!~"generated|vendored|lockfile"})
```

## The Grafana dashboard

Import [`vcs-activity/grafana-dashboard.json`](vcs-activity/grafana-dashboard.json)
(Dashboards, New, Import) and pick the Prometheus data source. It needs the
recording rules above. It shows commits and hand-written lines per author,
commits per repository, lines per file type, a seven-day moving total of
lines by change kind, merges per author, and per machine the pending and
skipped commits, the series left out by `max-series` and the age of the last
computation.

## How many series

A `(repository, author)` pair with a change in the last 90 days exports all
three windows of its commits and merges, and three windows of each
`(file_type, change)` it has: about `3 × (2 + file types × change kinds)`
series. A solo developer with 10 repositories exports a few hundred; a team
view of 30 repositories with 8 people each about fifteen thousand.

Past `max-series`, whole pairs are left out, never single series, so every
exported pair's totals stay whole. The pairs are ranked by their 90-day
lines, then their 90-day commits, then by repository and author name, and
exported in that order until the next pair does not fit; every machine
computing the same pairs leaves out the same ones. The number of series left
out is `ah_vcs_activity_series_dropped`, and `ah vcs-activity status` names
the pairs.

A pair with nothing in 90 days is sent once at 0 and then no longer.

## Without OTLP

`ah vcs-activity show --format prometheus` prints the same series in the
Prometheus text format. A timer that writes it into the node-exporter's
textfile directory
(<https://github.com/prometheus/node_exporter#textfile-collector>) serves
them without an OTLP pipeline:

```sh
ah vcs-activity show --format prometheus > /var/lib/node_exporter/ah_vcs.prom.tmp \
  && mv /var/lib/node_exporter/ah_vcs.prom.tmp /var/lib/node_exporter/ah_vcs.prom
```

## Privacy

What leaves the machine is aggregate counts under the labels above: never a
commit id, message, path, branch name or signing key. The `author` label is
an author key you registered, or an email unless you set
`unresolved-authors = "other"` or `"drop"`. The
counts are never part of Agent Harbor's public telemetry badges. The forge import sends GitHub or
GitLab the repository, commit id or email it asks about, and only when you
turned it on.
