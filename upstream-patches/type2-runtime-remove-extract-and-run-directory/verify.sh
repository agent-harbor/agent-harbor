#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Runs this bundle's own regression test (from its patch) against the runtime
# built from the base commit with and without the patch, and optionally
# against upstream's release binary (RELEASE_RUNTIME). See
# ../type2-runtime-verify.sh for the inputs.
# Exit status: 0 fixed, 1 reproduced, 2 inconclusive.
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec "$here/../type2-runtime-verify.sh" "$here"
