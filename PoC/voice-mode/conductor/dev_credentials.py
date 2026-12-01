# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The voice PoC's secrets, read from the team's dev-credentials location.

metacraft-dev-guidelines policies/dev-credentials.md (approved 2026-11-12): a
consumer reads each secret from a file in its set's directory,
`$AGENT_HARBOR_VOICE_CREDENTIALS_DIR`, else
`${XDG_CONFIG_HOME:-$HOME/.config}/metacraft/dev-credentials/agent-harbor-voice`.
The team's copies are sealed with age in infra and placed there by its Nix
module; anyone may put their own file there by hand. A secret is never taken
from an environment variable or the command line, and never printed: errors
name the path, not the value.

The call engine's bearer token (`call-engine-token`, call_server.py's engine
endpoint) is read this way, and so is the inference node's key
(node_auth.py), which is optional until the node asks for it.
"""

from __future__ import annotations

import os
import stat
from pathlib import Path

SET = "agent-harbor-voice"


class CredentialError(RuntimeError):
    """A secret that is missing, unsafe or empty; the message names the path only."""


def credentials_dir(set_name: str = SET, env=None) -> Path:
    """The set's directory, by the policy's order (§3.1): the variable, else the standard location."""
    env = os.environ if env is None else env
    var = set_name.upper().replace("-", "_").replace(".", "_") + "_CREDENTIALS_DIR"
    if env.get(var):
        return Path(env[var]).expanduser()
    config = env.get("XDG_CONFIG_HOME") or str(Path(env.get("HOME", "~")).expanduser() / ".config")
    return Path(config) / "metacraft" / "dev-credentials" / set_name


def read_secret(name: str, set_name: str = SET, env=None) -> str:
    """One secret file of the set, stripped of surrounding whitespace.

    Refused (CredentialError) when it is missing, when the file is readable by
    group or others (a secret another account could read is already leaked),
    or when it is empty."""
    if not name or "/" in name or name.startswith("."):
        raise ValueError(f"not a credential file name: {name!r}")
    path = credentials_dir(set_name, env) / name
    try:
        st = path.stat()
    except FileNotFoundError:
        raise CredentialError(f"{path}: missing (dev-credentials set {set_name!r})") from None
    if not stat.S_ISREG(st.st_mode):
        raise CredentialError(f"{path}: not a regular file")
    if st.st_mode & 0o077:
        raise CredentialError(f"{path}: readable by group or others (mode {stat.S_IMODE(st.st_mode):o}); "
                              "chmod 600 it")
    value = path.read_text(encoding="utf-8").strip()
    if not value:
        raise CredentialError(f"{path}: empty")
    return value


def read_secret_if_present(name: str, set_name: str = SET, env=None) -> str | None:
    """As read_secret, but None when the file is absent: for a secret that is
    needed only once a service starts asking for it (the inference node's key,
    node_auth.py). A file that is there but unsafe or empty is still refused."""
    try:
        return read_secret(name, set_name, env)
    except CredentialError:
        if (credentials_dir(set_name, env) / name).exists():
            raise
        return None
