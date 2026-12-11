#!/bin/sh
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The install scriptlet of agent-harbor-keyring, the Arch package of the keys
# that sign the Agent Harbor Arch repository (specs/Packaging.md § "Signed
# Arch and Alpine repositories"; metacraft-dev-guidelines
# policies/package-repository-keys.md § 4.1, rule 2).
#
# nFPM writes this body as both post_install() and post_upgrade() of the
# package's .INSTALL. pacman runs them from the root directory, hence the
# relative usr/bin/pacman-key, exactly as archlinux-keyring.install does
# (https://gitlab.archlinux.org/archlinux/archlinux-keyring/-/blob/master/keyring.install).
#
# pacman verifies only against its own GnuPG keyring, so a key reaches it only
# through pacman-key: --populate agent-harbor imports
# /usr/share/pacman/keyrings/agent-harbor.gpg, locally signs the keys listed
# in agent-harbor-trusted and disables those in agent-harbor-revoked
# (pacman-key(8)). This is the guideline's one exception to "no scriptlet
# writes trust". It runs only when `pacman-key -l` succeeds, that is when
# pacman's keyring has been initialised; pacman-key takes no pacman database
# lock, so it is safe inside the transaction. Nothing here sets shell
# options: the body runs in pacman's own scriptlet shell.
if usr/bin/pacman-key -l >/dev/null 2>&1; then
  usr/bin/pacman-key --populate agent-harbor
fi
