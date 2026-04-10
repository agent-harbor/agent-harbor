#!/usr/bin/env python3
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# speech-dispatcher output module for Agent Harbor.
#
# This is a minimal speech-dispatcher output module that captures all
# speech events and forwards them as NDJSON over a Unix domain socket.
# It also appends to a log file so that CLI query commands can read
# events even from a separate process.
#
# Installation:
#   1. Copy this file to /etc/speech-dispatcher/modules/
#      or ~/.config/speech-dispatcher/modules/
#   2. Add to speechd.conf:
#        AddModule "ah-agent-harbor" "sd_generic" "ah-agent-harbor.conf"
#   3. Set as default output module:
#        DefaultModule ah-agent-harbor
#
# Protocol:
#   speech-dispatcher communicates with output modules via stdin/stdout
#   using a simple line-based protocol. This module reads commands from
#   stdin and writes NDJSON to the configured Unix socket + log file.

import json
import os
import socket
import sys
import time
from datetime import datetime, timezone

# ---------------------------------------------------------------------------
# Configuration
# ---------------------------------------------------------------------------

SOCKET_PATH = os.environ.get(
    "AH_SPEECH_SOCKET", "/tmp/ah-speech-dispatcher.sock"
)
LOG_PATH = SOCKET_PATH + ".log"

# ---------------------------------------------------------------------------
# State
# ---------------------------------------------------------------------------

_seq_counter = 0
_sock = None


def _connect_socket():
    """Try to connect to the Agent Harbor speech capture socket."""
    global _sock
    if _sock is not None:
        return _sock

    try:
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.connect(SOCKET_PATH)
        _sock = s
        return _sock
    except OSError:
        # Socket not available yet; capture daemon may not be running.
        return None


def _emit_event(text: str, kind: str = "announcement"):
    """Write a speech event as NDJSON to socket and log file."""
    global _seq_counter
    _seq_counter += 1

    event = {
        "text": text,
        "kind": kind,
        "source": "orca",
        "timestamp": datetime.now(timezone.utc).isoformat(),
        "seq": _seq_counter,
    }
    line = json.dumps(event, ensure_ascii=False) + "\n"

    # Append to persistent log.
    try:
        with open(LOG_PATH, "a", encoding="utf-8") as f:
            f.write(line)
    except OSError:
        pass

    # Send over Unix socket (best-effort).
    sock = _connect_socket()
    if sock is not None:
        try:
            sock.sendall(line.encode("utf-8"))
        except OSError:
            # Connection lost; reset for next attempt.
            global _sock
            _sock = None


# ---------------------------------------------------------------------------
# speech-dispatcher output module protocol
# ---------------------------------------------------------------------------

def _classify_kind(text: str) -> str:
    """Heuristic to classify the speech event kind."""
    lower = text.lower()
    if any(w in lower for w in ["alert", "notification", "error", "warning"]):
        return "alert"
    if any(w in lower for w in ["focused", "selected", "checked", "expanded"]):
        return "state"
    if any(w in lower for w in ["button", "text field", "label", "link", "heading"]):
        return "label"
    return "announcement"


def main():
    """Main loop: read speech-dispatcher commands from stdin."""
    # Acknowledge that we are ready.
    print("299-OUTPUT MODULE ACTIVE", flush=True)
    print("299 OK", flush=True)

    current_text_parts = []

    for raw_line in sys.stdin:
        line = raw_line.strip()

        if not line:
            continue

        if line == "SPEAK":
            current_text_parts = []

        elif line == ".":
            # End of text block — emit the collected speech.
            text = " ".join(current_text_parts).strip()
            if text:
                kind = _classify_kind(text)
                _emit_event(text, kind)
            current_text_parts = []
            print("200 OK SPEAKING", flush=True)

        elif line == "STOP":
            print("200 OK STOPPED", flush=True)

        elif line == "PAUSE":
            print("200 OK PAUSED", flush=True)

        elif line == "RESUME":
            print("200 OK RESUMED", flush=True)

        elif line == "QUIT":
            print("200 OK QUIT", flush=True)
            break

        elif line.startswith("SET"):
            # Acknowledge SET commands (voice, rate, pitch, etc.)
            print("200 OK SET", flush=True)

        elif line.startswith("AUDIO"):
            print("200 OK AUDIO", flush=True)

        elif line.startswith("LIST"):
            # List voices — return a single synthetic voice.
            print("200-agent-harbor\ten\tnone", flush=True)
            print("200 OK LIST", flush=True)

        else:
            # Accumulate text lines between SPEAK and "."
            current_text_parts.append(line)

    # Clean up socket.
    global _sock
    if _sock is not None:
        try:
            _sock.close()
        except OSError:
            pass


if __name__ == "__main__":
    main()
