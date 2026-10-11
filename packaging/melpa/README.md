# Agent Harbor MELPA submission

This directory holds the recipe intended for `melpa/melpa/recipes/agent-harbor`:

```elisp
(agent-harbor
 :fetcher github
 :repo "agent-harbor/agent-harbor.el")
```

`agent-harbor/agent-harbor.el` is a generated mirror of `ide-plugins/emacs/`
in this repository — see [`ide-plugins/mirrors/README.md`](../../ide-plugins/mirrors/README.md).
`agent-harbor.el` carries the package metadata `package-build` reads, and the
mirror's root holds nothing but the package's own `*.el` files, so the recipe
needs no `:files` clause.

## Why not point the recipe at the monorepo

It used to, with `:files ("ide-plugins/emacs/*.el")`. MELPA does support that:
a `:files` glob can reach into a subdirectory, and the package would build.
What it cannot avoid is the clone — `package-build` fetches the whole
repository on every build, which here means hundreds of megabytes of Rust, a
web UI and VM recipes for a few tens of kilobytes of Elisp. MELPA's own
contributing guide asks for a dedicated repository in exactly this situation,
and the same clone is paid by every `straight.el` and `package-vc-install`
user. The mirror is a 452K tree.

## Submission steps

Adding a package to MELPA is a one-time pull request and cannot be automated.

1. Publish the Emacs mirror at least once, so the recipe resolves:
   `just ide-publish-editor-mirrors --target emacs`.
2. Check the package the way MELPA will — header and footer conventions,
   byte-compilation, the `Version:` header:
   `just ide-publish-editor-mirrors --check --target emacs`.
3. Fork <https://github.com/melpa/melpa>, copy `packaging/melpa/agent-harbor`
   to `recipes/agent-harbor`, and run MELPA's own recipe checks from that
   checkout.
4. Open a pull request against `melpa/melpa`, following
   [its contributing guide](https://github.com/melpa/melpa/blob/master/CONTRIBUTING.org).

After it is merged, MELPA builds the package from the mirror's default branch
and MELPA Stable builds it from the mirror's version tags, which
`.github/workflows/editor-plugin-mirrors.yml` pushes on every release. Nothing
further is needed per release.

No live MELPA pull request has been opened yet.
