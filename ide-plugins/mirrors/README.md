# Editor plugin mirrors

The Neovim and Emacs plugins live in this monorepo, under `ide-plugins/nvim/`
and `ide-plugins/emacs/`, and are **published** to two small generated
repositories:

| Plugin         | Source               | Mirror                                                                                | Registry                             |
| -------------- | -------------------- | ------------------------------------------------------------------------------------- | ------------------------------------ |
| Neovim / Vim 9 | `ide-plugins/nvim/`  | [`agent-harbor/agent-harbor.nvim`](https://github.com/agent-harbor/agent-harbor.nvim) | — (plugin managers install from git) |
| Emacs          | `ide-plugins/emacs/` | [`agent-harbor/agent-harbor.el`](https://github.com/agent-harbor/agent-harbor.el)     | MELPA                                |

## Why

Editor plugin managers install from a git repository and clone all of it.
Pointing `lazy.nvim` at the monorepo with `rtp = "ide-plugins/nvim"` — which
is what the install instructions used to say — costs a user hundreds of
megabytes of Rust, a web UI and VM recipes to put a few tens of kilobytes of
Lua on the runtime path.

MELPA is the same story with one wrinkle: a recipe's `:files` glob _can_ reach
into a subdirectory, and the MELPA recipe here did exactly that
(`:files ("ide-plugins/emacs/*.el")`). What it cannot avoid is the clone —
`package-build` fetches the whole repository on every build — and MELPA's
contributing guide asks for a dedicated repository in precisely this
situation.

A mirror is the delivery artifact. The monorepo stays the single source of
truth, so no editor-visible behaviour can be changed in a mirror and drift
from the code the rest of the product is built against.

## How

`scripts/ide-publish-editor-mirrors.cjs` builds the mirror tree and pushes
it. Nothing in a mirror is hand-written: the plugin files are copied, and
`README.md`, `CONTRIBUTING.md`, `LICENSE` and the rockspec are generated from
the templates in this directory.

```
just ide-publish-editor-mirrors --dry-run        # build both trees, print the diff
just ide-publish-editor-mirrors --check          # the CI gate: build and validate only
just ide-publish-editor-mirrors --target nvim    # one mirror
```

`.github/workflows/editor-plugin-mirrors.yml` runs it:

- **on a `v*` release tag** — publishes both mirrors to their default branch
  and tags each with the release version;
- **on pull requests** touching either plugin — `--check` only, so a change
  that would break publishing fails before it is merged;
- **manually**, with `dry_run` defaulting to true and a `channel` choice; the
  `dev` channel updates each mirror's `dev` branch without tagging, so the
  development head can be made installable without waiting for a release.

The dev channel is on demand rather than on every push to `dev` for the same
reason `dev` skips CI: runner capacity. A `paths` filter would have been the
alternative, but GitHub evaluates `paths` for a tag push against that push's
commit range, which is empty for a tag placed on an existing commit — the
release would silently not publish.

Publishing is gated on the `ENABLE_PUBLIC_RELEASE` repository variable, like
the other public-repository syncs, and the mirror names come from
`EDITOR_MIRROR_NVIM_REPO` / `EDITOR_MIRROR_EMACS_REPO` (defaulting to the
table above).

Both jobs run in the `editor-plugins` dev shell — node, Neovim, Emacs, just,
rsync, git — rather than `default`. That shell's closure is four times smaller
(2476 store paths against 9751), which matters because four runs in two days
failed on `cache.nixos.org` timeouts while realising `default`, the v0.6.10
release publish among them.

### Publishing an older release than the mirror carries

A re-run of a failed older release job, or a tag applied out of order, would
otherwise push older plugin code onto the branch every user tracks. The
publisher reads the version a mirror currently carries out of the file it
stamps, and when the version being published is older it commits on a detached
HEAD and pushes only the tag, leaving the branch where it is. A `-dev` or
`snapshot` stamp is not a release and never blocks one.

## Versioning

Both plugins are versioned with the `ah` binary: a `v0.6.8` release tag
publishes plugin version `0.6.8` and tags each mirror `v0.6.8`. The version
is stamped into the mirror at publish time — a monorepo checkout reports
`0.0.0-dev`, because in the monorepo there is no release to name.

What the plugins carry by hand is the _floor_: the oldest `ah` release
providing every CLI surface they call
(`lua/agent-harbor/version.lua`'s `ah_min`,
`agent-harbor-ah-minimum-version`). Users install the plugin and `ah`
separately, so this is the only honest way to describe the coupling, and
`:checkhealth agent-harbor` / `M-x agent-harbor-doctor` report a mismatch.
The publisher refuses to publish a version older than its own floor.

## MELPA

The recipe to submit lives at [`packaging/melpa/agent-harbor`](../../packaging/melpa/agent-harbor),
alongside every other packaging artifact, and points at the Emacs mirror.
`packaging/melpa/README.md` carries the submission procedure; it is a one-time
pull request against [`melpa/melpa`](https://github.com/melpa/melpa) and
cannot be automated. Once merged, MELPA builds from the mirror's default
branch and MELPA Stable from its version tags, which the release workflow
pushes, so nothing is needed per release.

luarocks is deliberately not used as a registry: the generated rockspec lets
`rocks.nvim` install from the mirror's tag, which is what its users expect,
without a second account and API key in the release path.
