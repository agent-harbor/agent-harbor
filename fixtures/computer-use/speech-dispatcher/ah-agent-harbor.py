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
#
# Where the capture goes:
#   Everything the screen reader says ends up in the log, so the socket and
#   the log live in a directory only this user can enter, never in the shared
#   /tmp: `$XDG_RUNTIME_DIR/ah-speech/ah-speech-dispatcher.sock` or, without a
#   usable runtime directory, the per-user `/tmp/ah-speech-<uid>/` -- the
#   default `ah desktop sr-start` must bind too (speech.rs in
#   crates/ah-cli/src/use_cmd/desktop/). `AH_SPEECH_SOCKET` overrides it; the
#   directory it names must then already be private to this user. The log is
#   created 0600, never through a symbolic link, and only ever appended to
#   when it is this user's own regular file.

import errno
import json
import os
import socket
import stat
import sys
from datetime import datetime, timezone

# ---------------------------------------------------------------------------
# Configuration
# ---------------------------------------------------------------------------

# The socket's file name, and the private directory that holds it, the log and
# `ah`'s pid file. `ah` (crates/ah-cli/src/use_cmd/desktop/speech.rs) must use
# the same names; the directory name is also `AH_TAP_PRIVATE_DIR_NAME` in
# fixtures/computer-use/speech-provider/ah_speech_tap_files.h.
SOCKET_NAME = "ah-speech-dispatcher.sock"
PRIVATE_DIR_NAME = "ah-speech"

# Permission bits that let another account into a directory or file.
_GROUP_OTHER_BITS = 0o077
# Permission bits that let another account create, rename or delete entries.
_GROUP_OTHER_WRITE = 0o022

# Linux defines both; the fallbacks keep the module importable elsewhere.
_O_CLOEXEC = getattr(os, "O_CLOEXEC", 0)
_O_DIRECTORY = getattr(os, "O_DIRECTORY", 0)


class UnsafeCapturePath(PermissionError):
    """A capture path another account could read, replace or redirect.

    A subclass of `PermissionError`, and so of `OSError`: the protocol loop
    treats it like any other failed write and keeps answering
    speech-dispatcher, while the utterance stays out of the unsafe file.
    """

    def __init__(self, path: str, reason: str):
        super().__init__(errno.EPERM, f"refusing {path}: {reason}", path)


class CapturePaths:
    """Where one capture writes.

    `owns_directory` is true only for the default location, whose last
    component is ours by name: it may be created (0700) and tightened. A
    directory named through `AH_SPEECH_SOCKET` is only ever checked.
    """

    def __init__(self, socket_path: str, owns_directory: bool):
        self.socket = socket_path
        # `ah` reads `<socket>.log`, appending the suffix rather than
        # replacing an extension (`speech_log_path` in speech.rs).
        self.log = socket_path + ".log"
        self.directory = os.path.dirname(socket_path) or "."
        self.owns_directory = owns_directory


def _runtime_dir_is_usable(runtime_dir: str, euid: int) -> bool:
    """Whether `$XDG_RUNTIME_DIR` may hold this user's private directory.

    It must be an absolute path to a real directory (not a symbolic link) that
    this user owns and no other account can write to; otherwise another
    account could swap our directory inside it. `ah` must apply the same
    rule, so that the module and `ah` agree on the default.
    """
    if not runtime_dir or not os.path.isabs(runtime_dir):
        return False
    try:
        st = os.lstat(runtime_dir)
    except OSError:
        return False
    return (
        stat.S_ISDIR(st.st_mode)
        and st.st_uid == euid
        and stat.S_IMODE(st.st_mode) & _GROUP_OTHER_WRITE == 0
    )


def default_private_dir(environ=None, euid=None) -> str:
    """This user's private capture directory (not created here)."""
    environ = os.environ if environ is None else environ
    euid = os.geteuid() if euid is None else euid
    runtime_dir = environ.get("XDG_RUNTIME_DIR", "")
    if _runtime_dir_is_usable(runtime_dir, euid):
        return os.path.join(runtime_dir, PRIVATE_DIR_NAME)
    # Per user, like tmux's `/tmp/tmux-<uid>`: a fixed name in the shared
    # /tmp would belong to whichever account created it first.
    return f"/tmp/{PRIVATE_DIR_NAME}-{euid}"


def resolve_capture_paths(environ=None, euid=None) -> CapturePaths:
    """The capture paths for this process: `AH_SPEECH_SOCKET`, or the default."""
    environ = os.environ if environ is None else environ
    explicit = environ.get("AH_SPEECH_SOCKET", "")
    if explicit:
        return CapturePaths(explicit, owns_directory=False)
    directory = default_private_dir(environ, euid)
    return CapturePaths(os.path.join(directory, SOCKET_NAME), owns_directory=True)


def ensure_private_dir(path: str, *, create: bool, euid=None) -> None:
    """Make sure `path` is a directory only this user can enter.

    With `create`, a missing directory is made 0700 and an existing one of
    ours that is open to others is tightened to 0700. Without it the
    directory must already be private. Either way it must be a real
    directory owned by this user: a symbolic link is refused, never followed,
    wherever it points. The checks and the tightening go through one
    descriptor, so nothing can be swapped in between.
    """
    euid = os.geteuid() if euid is None else euid
    if create:
        try:
            os.mkdir(path, 0o700)
        except FileExistsError:
            pass
    try:
        fd = os.open(path, os.O_RDONLY | _O_DIRECTORY | os.O_NOFOLLOW | _O_CLOEXEC)
    except OSError as error:
        if error.errno in (errno.ELOOP, errno.ENOTDIR):
            raise UnsafeCapturePath(path, "it is not a directory (a symbolic link is never followed)") from error
        raise
    try:
        st = os.fstat(fd)
        if not stat.S_ISDIR(st.st_mode):
            raise UnsafeCapturePath(path, "it is not a directory")
        if st.st_uid != euid:
            raise UnsafeCapturePath(path, f"it belongs to uid {st.st_uid}, not to this user (uid {euid})")
        mode = stat.S_IMODE(st.st_mode)
        if mode & _GROUP_OTHER_BITS:
            if not create:
                raise UnsafeCapturePath(path, f"its mode {mode:04o} lets other accounts in; expected 0700")
            os.fchmod(fd, 0o700)
    finally:
        os.close(fd)


def append_private_line(path: str, data: bytes, euid=None) -> None:
    """Append `data` to `path`, a 0600 file of this user's.

    `O_NOFOLLOW`: a symbolic link at `path` is refused, never written
    through. `O_NONBLOCK`: a FIFO at `path` fails instead of blocking the
    module. The descriptor is then checked to be this user's own regular
    file before a byte is written, and an older, looser log of ours is
    tightened to 0600.
    """
    euid = os.geteuid() if euid is None else euid
    flags = os.O_WRONLY | os.O_CREAT | os.O_APPEND | os.O_NOFOLLOW | os.O_NONBLOCK | _O_CLOEXEC
    try:
        fd = os.open(path, flags, 0o600)
    except OSError as error:
        if error.errno == errno.ELOOP:
            raise UnsafeCapturePath(path, "it is a symbolic link, which is never followed") from error
        raise
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode):
            raise UnsafeCapturePath(path, "it is not a regular file")
        if st.st_uid != euid:
            raise UnsafeCapturePath(path, f"it belongs to uid {st.st_uid}, not to this user (uid {euid})")
        if stat.S_IMODE(st.st_mode) & _GROUP_OTHER_BITS:
            os.fchmod(fd, 0o600)
        view = memoryview(data)
        while view:
            written = os.write(fd, view)
            view = view[written:]
    finally:
        os.close(fd)


# What the module left in the shared /tmp before SEC-518: every utterance, in
# a log other accounts could read. Removed when the module starts.
LEGACY_SHARED_LOGS = ("/tmp/ah-speech-dispatcher.sock.log",)


def remove_legacy_shared_logs(paths=LEGACY_SHARED_LOGS, euid=None) -> list:
    """Unlink the old shared-/tmp capture logs that are this user's own regular files.

    `lstat` decides, so a symbolic link is left alone (its target is never
    touched) and so is anything another account owns. In the sticky /tmp no
    other account can swap a file of ours between the check and the unlink.
    Returns the paths removed.
    """
    euid = os.geteuid() if euid is None else euid
    removed = []
    for path in paths:
        try:
            st = os.lstat(path)
        except OSError:
            continue
        if not stat.S_ISREG(st.st_mode) or st.st_uid != euid:
            continue
        try:
            os.unlink(path)
        except OSError:
            continue
        removed.append(path)
    return removed


def append_log_line(paths: CapturePaths, line: str, euid=None) -> None:
    """Append one NDJSON line to the capture log, inside the private directory."""
    ensure_private_dir(paths.directory, create=paths.owns_directory, euid=euid)
    append_private_line(paths.log, line.encode("utf-8"), euid=euid)


def connect_capture_socket(paths: CapturePaths, euid=None):
    """Connect to `ah`'s capture socket, or return `None`.

    Only a socket of this user's, in the private directory, is connected to:
    the stream carries everything the screen reader says.
    """
    euid = os.geteuid() if euid is None else euid
    ensure_private_dir(paths.directory, create=False, euid=euid)
    st = os.lstat(paths.socket)
    if not stat.S_ISSOCK(st.st_mode) or st.st_uid != euid:
        raise UnsafeCapturePath(paths.socket, "it is not a socket of this user's")
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        s.connect(paths.socket)
    except OSError:
        s.close()
        raise
    return s


# The paths this process captures to, resolved once at start-up.
PATHS = resolve_capture_paths()
SOCKET_PATH = PATHS.socket
LOG_PATH = PATHS.log

# ---------------------------------------------------------------------------
# State
# ---------------------------------------------------------------------------

_seq_counter = 0
_sock = None
_warned = set()


def _warn_once(message: str) -> None:
    """Report a refused capture path once, on stderr.

    stdout is speech-dispatcher's protocol channel, so diagnostics go to
    stderr, and only once each, so a refused path cannot flood the log.
    """
    if message in _warned:
        return
    _warned.add(message)
    print(f"ah-agent-harbor: {message}", file=sys.stderr, flush=True)


def _connect_socket():
    """Try to connect to the Agent Harbor speech capture socket."""
    global _sock
    if _sock is not None:
        return _sock

    try:
        _sock = connect_capture_socket(PATHS)
        return _sock
    except UnsafeCapturePath as error:
        _warn_once(str(error))
        return None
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
        append_log_line(PATHS, line)
    except UnsafeCapturePath as error:
        _warn_once(str(error))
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
    remove_legacy_shared_logs()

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
