#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

if command -v ajv >/dev/null 2>&1; then
  AJV=ajv
else
  if [ -n "${IN_NIX_SHELL:-}" ]; then
    echo "Error: 'ajv' is missing inside Nix dev shell. Add pkgs.nodePackages.\"ajv-cli\" to flake.nix devShell inputs." >&2
    exit 127
  fi
  echo "ajv not found; falling back to 'yarn dlx ajv-cli' outside Nix shell (requires network)" >&2
  AJV='yarn dlx ajv-cli'
fi

# Every published schema is draft 2020-12 (`$schema` in each file). A schema
# may reference a sibling by file name, so every other schema is registered as
# a reference.
schemas=(specs/Schemas/*.json)
for f in "${schemas[@]}"; do
  echo "Validating $f"
  refs=()
  for other in "${schemas[@]}"; do
    [ "$other" = "$f" ] || refs+=(-r "$other")
  done
  $AJV compile --spec=draft2020 --strict=false -s "$f" "${refs[@]}"
done

# Golden documents of a versioned protocol must validate against its schema.
# The Rust tests `test_materializer_schema_golden_v1` and
# `test_backend_wire_form_golden` additionally check each one against exactly
# its own definition.
for protocol in project-materializer.v1 cache-backend.v1; do
  for golden in "specs/Schemas/$protocol.golden"/*.json; do
    echo "Validating $golden"
    $AJV validate --spec=draft2020 --strict=false \
      -s "specs/Schemas/$protocol.schema.json" -d "$golden"
  done
done

# The fleet balance fixture snapshots are shared by the Rust contract test
# (`crates/ah-rest-api-contract/tests/fleet_balance_fixtures.rs`, which also
# checks the balance model's arithmetic) and the tray popup's Slint screenshot
# tests; each one is a complete `GET /api/v1/fleet/balance` body.
for fixture in fixtures/fleet-balance/snapshots/*.json; do
  echo "Validating $fixture"
  $AJV validate --spec=draft2020 --strict=false \
    -s specs/Schemas/fleet-balance-snapshot.v1.schema.json -d "$fixture"
done

echo All schemas valid.
