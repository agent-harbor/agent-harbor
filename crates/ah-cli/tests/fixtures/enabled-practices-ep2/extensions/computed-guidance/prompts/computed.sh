#!/bin/sh
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Enabled-Practices EP2 fixture prompt program: prints a heading and the JSON
# document it received on stdin, and nothing derived from anything else.
printf '## Computed guidance (EP2-FIXTURE-PROGRAM)\n\nInput: '
cat
printf '\n'
