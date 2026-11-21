<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# Agent Harbor Helm chart (deprecated)

**Unpublished and broken:** the image it deploys is discontinued and its args
do not parse; see specs/Packaging.md § Discontinued: the Docker image.

No workflow publishes this chart. It deploys `ghcr.io/agent-harbor/agent-harbor`
(`values.yaml`), which is no longer built or published, and the `ah` in the
tags that remain does not accept the arguments the chart passes. The chart is
kept, marked `deprecated: true` in `Chart.yaml`, until a server-only image for
the hub is specified; that needs a specification of its own.

Decision D2 (a), approved by Zahary Karadjov, 2026-11-21.
