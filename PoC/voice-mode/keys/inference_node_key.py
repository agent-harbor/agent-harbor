# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Agent Harbor inference node's key, for the voice PoC's clients (IN-AREQ9).

The voice services on gpu-server-002 (the talker's WebSocket on :8770,
Speaches STT on :8771, Kokoro-FastAPI TTS on :8772) move behind the Agent
Harbor inference node, which requires `Authorization: Bearer <key>` on every
request, HTTP and the WebSocket upgrade alike, once it is cut over. There is
one shared key per node. It reaches client hosts through the same
dev-credentials set as the Gemini key (keys/README.md; metacraft-dev-guidelines
`policies/dev-credentials.md`), as one file per node:

    ${AGENT_HARBOR_VOICE_CREDENTIALS_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/metacraft/dev-credentials/agent-harbor-voice}/inference-node-<host>-key

where <host> is the URL's hostname without its domain suffix
(`gpu-server-002.home.arpa` -> `gpu-server-002`). An IP-address literal is
kept whole, since it has no domain to strip.

`auth_headers(url)` gives the header for a request to `url`, or `{}` when the
file is missing or empty, so a client behaves exactly as before until the
key is deployed. That tolerance is the cut-over's, and is a deliberate
departure from the policy's §3.4 ("fail clearly when a file is missing"):
before the cut-over the node takes no key, and the PoC's clients must keep
working on hosts that have not received one. A loopback URL never gets a
header: local services are not behind the node.

The keys are read **once, when this module is imported** (`reload()`), so
a client reads them at start-up and `auth_headers()` does no file I/O: it
can sit on a request inside a timed span without changing what is timed.
Following the policy's §3.3, symbolic links are followed, and a key file
that its group or other users can access, a set directory that is not 0700,
or a file that cannot be read is refused: `auth_headers()` for that node
raises `InferenceNodeKeyError`, whose message names the path (and the mode),
as keys/gemini-key.sh refuses them. Nothing here prints, logs or puts the key
in an exception message or a `repr` (§3.6).

Standard library only: the clients run in several environments (the
conductor's venv, `uv run --script` benches, the system python3).
"""

from __future__ import annotations

import ipaddress
import os
import stat
from pathlib import Path
from urllib.parse import urlsplit

SET_NAME = "agent-harbor-voice"
DIR_VARIABLE = "AGENT_HARBOR_VOICE_CREDENTIALS_DIR"
LOOPBACK_NAMES = frozenset({"localhost", "localhost.localdomain", "ip6-localhost", "ip6-loopback"})


class InferenceNodeKeyError(Exception):
    """A key file is present but unsafe to use (its message names the path and mode, never the key)."""


def credentials_dir() -> Path:
    """The `agent-harbor-voice` set directory: the override variable if set and non-empty, else the standard one."""
    override = os.environ.get(DIR_VARIABLE)
    if override:
        return Path(override)
    base = os.environ.get("XDG_CONFIG_HOME") or str(Path.home() / ".config")
    return Path(base) / "metacraft" / "dev-credentials" / SET_NAME


def _is_ip(host: str) -> bool:
    try:
        ipaddress.ip_address(host)
    except ValueError:
        return False
    return True


def _is_loopback(host: str) -> bool:
    host = host.lower().rstrip(".")
    if host in LOOPBACK_NAMES or host.endswith(".localhost"):
        return True
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


def node_name(host: str) -> str:
    """`host` without its domain suffix (`gpu-server-002.home.arpa` -> `gpu-server-002`); an IP literal is kept."""
    host = host.lower().rstrip(".")
    if _is_ip(host):
        return host
    return host.split(".", 1)[0]


def key_file(host: str) -> Path:
    """The key file of the inference node at `host` (a hostname, with or without its domain)."""
    return credentials_dir() / f"inference-node-{node_name(host)}-key"


def _mode_text(path: Path) -> str:
    return stat.filemode(path.stat().st_mode)


def _check_modes(path: Path) -> None:
    """Refuse a set directory that is not 0700 or a key file others can access (policy §3.3)."""
    directory = path.parent
    dir_mode = directory.stat().st_mode
    if stat.S_IMODE(dir_mode) != 0o700:
        raise InferenceNodeKeyError(
            f"the key directory {directory} must be 0700 (drwx------); it is {_mode_text(directory)}. "
            f"Fix it with: chmod 700 \"{directory}\"")
    if stat.S_IMODE(path.stat().st_mode) & 0o077:
        raise InferenceNodeKeyError(
            f"the key file {path} must be accessible only to you (0600); it is {_mode_text(path)}. "
            f"Fix it with: chmod 600 \"{path}\"")


# node name -> its key, or the error that refuses its file. Filled by reload().
_keys: dict[str, str | InferenceNodeKeyError] = {}


def reload() -> None:
    """Read every node key in the set directory now. Runs once at import; tests call it after changing files."""
    _keys.clear()
    directory = credentials_dir()
    try:
        paths = sorted(directory.glob("inference-node-*-key"))
    except OSError:
        return
    for path in paths:
        # is_file() follows a symbolic link; a dangling one counts as absent, like a missing file.
        if not path.is_file():
            continue
        name = path.name[len("inference-node-"):-len("-key")]
        try:
            _check_modes(path)
            key = path.read_text(encoding="utf-8").strip()
        except InferenceNodeKeyError as e:
            _keys[name] = e
            continue
        except OSError:
            _keys[name] = InferenceNodeKeyError(f"the key file {path} cannot be read")
            continue
        if key:
            _keys[name] = key


def auth_headers(url: str) -> dict[str, str]:
    """`{"Authorization": "Bearer <key>"}` for a request to `url`, or `{}` without a key or for loopback.

    `url` is any URL the client is about to open (http, https, ws, wss). No
    file is read here (see reload()). Raises InferenceNodeKeyError when the
    node's key file was found unsafe or unreadable at start-up.
    """
    host = urlsplit(url).hostname
    if not host or _is_loopback(host):
        return {}
    entry = _keys.get(node_name(host))
    if entry is None:
        return {}
    if isinstance(entry, InferenceNodeKeyError):
        raise entry
    return {"Authorization": f"Bearer {entry}"}


reload()
