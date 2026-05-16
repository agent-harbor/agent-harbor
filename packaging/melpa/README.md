# Agent Harbor MELPA Submission

This directory contains the recipe intended for `melpa/melpa/recipes/agent-harbor`.

The recipe follows MELPA's documented recipe format:

- `:fetcher github` and `:repo` identify the upstream GitHub repository.
- `:files ("ide-plugins/emacs/*.el")` packages the Emacs Lisp files from the repo-local plugin directory into the package root.
- `agent-harbor.el` carries the package metadata used by package-build.

Submission steps:

1. Fork `https://github.com/melpa/melpa`.
2. Copy `packaging/melpa/agent-harbor` to `recipes/agent-harbor` in that fork.
3. Run the MELPA recipe checks from the MELPA repository.
4. Open a pull request against `melpa/melpa`.
5. After the repository has a release tag, verify the same recipe builds in MELPA Stable.

This repository stores the submission artifact and checklist only. A live MELPA PR has not been opened from this local workspace.
