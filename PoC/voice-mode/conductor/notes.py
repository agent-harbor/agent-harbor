# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""How a brain note is put to the live responder: the conductor inserts it
into its talker's conversation (conductor.py), and the latency bench types it
into a browser voice conversation (../latency/browser_brain.py). One template,
so both paths hand the responder the same words. Standard library only."""

NOTE_TEMPLATE = "[from the agent] {note}\n(Tell the user this now, briefly and in your own words.)"
