# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Agent Harbor reaper (AWC-AREQ5, layer L3): deletes `ah:managed` EC2
resources past their deadline. `decisions` is the pure policy, `ec2` the
EC2 side, `reaper.reap` one pass, `handler.lambda_handler` the Lambda."""
