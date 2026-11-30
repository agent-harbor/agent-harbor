# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The inference node's key: which requests carry it, and what a refusal means.

At IN4 inference-node puts STT (8771) and TTS (8772) on gpu-server-002 behind
its node, which answers 401 to any request, `/health` included, without
`Authorization: Bearer <key>` (its IN-AREQ9; its node's aggregate /health on
8769 and, at IN5, the talker on 8770 likewise). One key per node, shared by
every client host, delivered as the dev-credentials file
`inference-node-gpu-server-002-key` of the set agent-harbor-voice
(dev_credentials.py; inference-node's answers to call-demo, 2026-11-30).

The key goes only to the node's host, whatever the port, and never to any
other: the chat model, the cloud APIs and every other URL get no header, so a
key cannot leak through a URL that merely mentions the node. While the file is
absent no header is sent at all, so the services keep working as they do
before the cut-over. A file that is there but unsafe (readable by others) or
empty stops the client from starting, with the path named.

A 401 from the node is turned into NodeKeyError, whose message says whether
the key was refused or never sent, and names the file, never the key.
"""

from __future__ import annotations

from urllib.parse import urlsplit

from dev_credentials import read_secret_if_present

NODE_HOST = "gpu-server-002.home.arpa"
KEY_FILE = "inference-node-gpu-server-002-key"


class NodeKeyError(RuntimeError):
    """The inference node answered 401: its key was refused, or not sent."""


class NodeAuth:
    """The node's key and the hosts it is sent to.

    `key`: the bearer key, or None to send nothing. `hosts`: the node's host
    names, compared case-insensitively with a URL's host (tests point it at a
    local stub; everything else uses the default)."""

    def __init__(self, key: str | None, hosts=(NODE_HOST,)):
        self.key = key
        self.hosts = frozenset(h.lower() for h in hosts)

    @classmethod
    def from_credentials(cls, env=None) -> "NodeAuth":
        """The key from the dev-credentials set, or no key when its file is absent.
        Raises CredentialError for a file that is unsafe or empty."""
        return cls(read_secret_if_present(KEY_FILE, env=env))

    def applies(self, url: str) -> bool:
        """Whether `url` is on the node: its host, not anything else in it."""
        try:
            host = urlsplit(url).hostname
        except ValueError:
            return False
        return host is not None and host.lower() in self.hosts

    def headers(self, url: str) -> dict:
        """The headers a request to `url` adds: the key for the node, nothing otherwise."""
        if self.key and self.applies(url):
            return {"Authorization": f"Bearer {self.key}"}
        return {}

    def refusal(self, url: str) -> NodeKeyError:
        """The error for the node's 401 to a request to `url`."""
        if self.key:
            why = f"the inference node refused the key ({KEY_FILE}); it may have been rotated, so home-switch"
        else:
            why = f"the inference node needs its key, and {KEY_FILE} is not in the dev-credentials set"
        return NodeKeyError(f"{why} (401 from {url})")

    def check(self, status: int, url: str) -> None:
        """Raise NodeKeyError when `status` is the node's 401."""
        if status == 401 and self.applies(url):
            raise self.refusal(url)


NO_KEY = NodeAuth(None)
