#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The loopback ports and the build selector the TPWI local lane needs — the
# three third-party ingresses M30 D2 declared, served behind the shared
# development TLS edge.
#
#   source scripts/tpwi-local-lane-env.sh
#
# This script is SOURCED, never executed: its whole product is exported
# variables. It is the one place in this repository that says which loopback
# port each of the three ingresses binds, and it is read by a test in ANOTHER
# repository — see "THE PORT CONTRACT" below.
#
# ---------------------------------------------------------------------------
# WHAT THE LANE IS, IN ONE PARAGRAPH
# ---------------------------------------------------------------------------
#
# M30 D2 gave the third-party contract three ingresses, one per DECLARED
# ORIGIN, and D2b mounted every contract row on the entry point its own
# `host_origin` names. Each ingress listens on PLAIN HTTP on loopback; TLS is
# terminated by the workspace's one development edge, which fronts the three
# `*.agent-harbor.test` hostnames and proxies to these three ports. The edge
# and the certificates are `infra`'s (`infra/repro.nim`'s `edge` activity and
# `infra/lib/dev-certificates.nix`); the listeners are this repository's. So
# this file is one half of a two-repository contract, and the other half is a
# route table infra commits.
#
# ---------------------------------------------------------------------------
# THE PORT CONTRACT, AND WHY THE NUMBERS LIVE HERE
# ---------------------------------------------------------------------------
#
# `infra/repro.nim` declares the edge's route members, and a member names the
# loopback port it proxies to. Two literals able to disagree is a drift that
# COMPILES and then serves a hostname whose upstream is a closed port — a 502
# that reads as "the lane is down" rather than as "the table is wrong". So
# infra does not copy these numbers on trust: `infra/tests/unit/
# test-dev-edge-route-table.sh` reads THIS FILE and requires its own consts and
# route members to name the ports declared here, exactly as it already does for
# `isonim-platform/local-dev/config/env.sh`. It exits 77 — a third outcome its
# runner counts and names — when this repository is not checked out beside it,
# rather than reporting a pass it did not earn.
#
# Two consequences for how these three lines are written, both load-bearing:
#
#   * THE SHAPE IS `NAME="${NAME:-<default>}"`, one per line, with nothing
#     computed. The reading test is a `sed` over the file with comments
#     stripped, so a port assembled from an expression would be invisible to
#     it and the contract would silently stop being checked. An override is
#     still honoured for a developer whose host has one of these ports taken;
#     what the contract pins is the DEFAULT, which is what the committed route
#     table names.
#   * THE DECLARATION IS IN A SOURCED SHELL FILE, not in the Rust that binds.
#     The binary takes its three addresses from argv (see
#     `scripts/tpwi-local-lane-serve.sh`), so a Rust default would be a second
#     place a port could be spelled; and a cross-repository test that had to
#     compile Rust to read a number would be a test nobody runs.
#
# ---------------------------------------------------------------------------
# WHY THESE THREE NUMBERS
# ---------------------------------------------------------------------------
#
# Allocated rather than read off anything: nothing served these origins before
# M30 D5. The band is the one `infra/repro.nim`'s const block argues for and
# uses for every upstream it allocates — 19443 for the development issuer,
# 19500/19501 for CodeTracer's two local origins:
#
#   * a contiguous trio, so they read as one product's set;
#   * in the 19xxx block rather than the 3xxx/5xxx/8xxx bands where every
#     framework default sits, so a developer's unrelated dev server does not
#     collide with the lane;
#   * below 32768, this host's `net.ipv4.ip_local_port_range` floor (32768
#     60999, read 2026-11-27), so a transient client socket cannot be squatting
#     one when an ingress starts;
#   * checked free 2026-11-27: none of the three occurs as a word in any
#     tracked `*.nim`, `*.sh`, `*.nix`, `*.toml`, `*.rs`, `*.ya?ml` or `*.json`
#     of `infra`, `isonim-platform` or this repository, and nothing on this host
#     was listening anywhere in 19500-19599.
#
# ---------------------------------------------------------------------------
# WHICH ORIGIN EACH PORT SERVES — and why that is not spelled here
# ---------------------------------------------------------------------------
#
# The hostnames are NOT declared in this file, deliberately. They are
# `ah_platform_api::third_party::origins`' own constants under D4's
# `dev-origin-retarget` feature (`CANONICAL_APP_ORIGIN`, `EMBED_RELAY_ORIGIN`,
# `OAUTH_CALLBACK_ORIGIN` — `agent-harbor.test`, `embed.agent-harbor.test`,
# `callback.agent-harbor.test`), and the lane binary passes those CONSTANTS to
# the three `serve_*` entry points rather than any string from this
# environment. So the serving origin cannot drift from the declaration at all,
# and infra's route table reads the retarget spellings out of `origins.rs`
# itself. A copy of the three hostnames here would be a third place they could
# be spelled and the only one nothing checks.

# Not `set -euo pipefail`: this file is sourced, and those options would be
# inherited by the caller's shell.

# The authorization-server ingress: every row whose `host_origin` is
# `CANONICAL_APP_ORIGIN` (7 rows — `/oauth/authorize`, `/oauth/token`, the
# consent pair, `consent/{tx}/deliver`, `/tp/clients/{client_id}`,
# `/tp/grant/revoke`).
export AH_TPWI_LANE_CANONICAL_PORT="${AH_TPWI_LANE_CANONICAL_PORT:-19510}"

# The relay ingress: every `EMBED_RELAY_ORIGIN` row (6 — the five HTTP rows,
# plus the WebSocket upgrade `serve_relay` composes in) and the embed document.
export AH_TPWI_LANE_RELAY_PORT="${AH_TPWI_LANE_RELAY_PORT:-19511}"

# The callback ingress: the single `OAUTH_CALLBACK_ORIGIN` row,
# `POST /oauth/callback/{client_id}`.
export AH_TPWI_LANE_CALLBACK_PORT="${AH_TPWI_LANE_CALLBACK_PORT:-19512}"

# The cargo feature the lane MUST be built with, named once. D4's retarget is
# what makes the three origin constants `.test` names, so this is the selector
# a build command needs, not a switch that can turn the retarget off.
#
# CORRECTED 2026-11-27: this comment used to say the lane binary's
# `required-features` refuses to build without it. It has none, deliberately,
# and D5's own entry says why — `required-features = ["dev-origin-retarget"]`
# would make the target invisible to every CI leg, because platform's
# `test-platform-pg` and the parent's whole-workspace `just test-platform` both
# build DEFAULT features, so the lane would rot between the demos that use it.
# What actually happens is that the binary COMPILES in both configurations and
# REFUSES AT STARTUP in the default one, before opening any socket, with
# `REFUSAL_WITHOUT_RETARGET`. The distinction matters to a reader debugging a
# lane that started and then exited 1: the build was never the thing that would
# have stopped them.
export AH_TPWI_LANE_FEATURE="${AH_TPWI_LANE_FEATURE:-dev-origin-retarget}"

# Where the lane writes its log when something else runs it in the background
# (the smoke check does).
#
# In the worktree root, which makes it per-worktree by construction — two
# workspaces on this host cannot overwrite each other's log, which a shared
# `/tmp` path would allow. It cannot dirty the tree: `.gitignore`:122 is `*.log`
# (checked 2026-11-27 with `git check-ignore -v`), and a stray untracked file
# here is not a cosmetic matter — `repro sync` refuses a repo with uncommitted
# changes, so a lane run would otherwise break an unrelated workspace sync.
if [ -z "${AH_TPWI_LANE_LOG:-}" ]; then
  _ahl_root="$(git rev-parse --show-toplevel 2>/dev/null || pwd)"
  AH_TPWI_LANE_LOG="$_ahl_root/.tpwi-local-lane.log"
  unset _ahl_root
fi
export AH_TPWI_LANE_LOG
