#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Print, every INTERVAL_MS, which processes have CoreAudio input or output
running, as one JSON line: {"at": <epoch ms>, "running": [[pid, input, output], ...]}.

Used by audio-device-monitor.ts to show that a browser voice run never ran an
audio stream on a real device, attributed per process. macOS 14.2 added
CoreAudio "process objects" (AudioHardware.h: kAudioHardwarePropertyProcessObjectList
'prs#', kAudioProcessPropertyPID 'ppid', kAudioProcessPropertyIsRunningInput
'piri', kAudioProcessPropertyIsRunningOutput 'piro';
https://developer.apple.com/documentation/coreaudio/kaudiohardwarepropertyprocessobjectlist).
Read-only: it opens no stream and changes no device.

Standard library only (ctypes), so it runs on the system python3. Exits when
its stdin closes, so it never outlives the process that started it. On a
system without process objects it prints {"error": ...} once and exits 3.

    coreaudio-io-monitor.py [INTERVAL_MS]
"""

import ctypes
import json
import select
import struct
import sys
import time

COREAUDIO = "/System/Library/Frameworks/CoreAudio.framework/CoreAudio"
SYSTEM_OBJECT = 1  # kAudioObjectSystemObject


def fourcc(code: str) -> int:
    return struct.unpack(">I", code.encode("ascii"))[0]


class PropertyAddress(ctypes.Structure):
    _fields_ = [("selector", ctypes.c_uint32), ("scope", ctypes.c_uint32), ("element", ctypes.c_uint32)]


SCOPE_GLOBAL = fourcc("glob")
ELEMENT_MAIN = 0


class CoreAudio:
    def __init__(self):
        self.lib = ctypes.CDLL(COREAUDIO)

    def _read(self, obj: int, selector: str, ctype, count=None):
        addr = PropertyAddress(fourcc(selector), SCOPE_GLOBAL, ELEMENT_MAIN)
        size = ctypes.c_uint32(0)
        if count is None:
            status = self.lib.AudioObjectGetPropertyDataSize(obj, ctypes.byref(addr), 0, None, ctypes.byref(size))
            if status:
                raise OSError(status, f"AudioObjectGetPropertyDataSize {selector}")
            count = size.value // ctypes.sizeof(ctype)
        size.value = count * ctypes.sizeof(ctype)
        buf = (ctype * max(count, 1))()
        status = self.lib.AudioObjectGetPropertyData(obj, ctypes.byref(addr), 0, None, ctypes.byref(size), buf)
        if status:
            raise OSError(status, f"AudioObjectGetPropertyData {selector}")
        return list(buf)[: size.value // ctypes.sizeof(ctype)]

    def running(self):
        """[[pid, input running, output running]] for each process with IO running."""
        out = []
        for proc in self._read(SYSTEM_OBJECT, "prs#", ctypes.c_uint32):
            try:
                pid = self._read(proc, "ppid", ctypes.c_int32, 1)[0]
                inp = self._read(proc, "piri", ctypes.c_uint32, 1)[0]
                outp = self._read(proc, "piro", ctypes.c_uint32, 1)[0]
            except OSError:
                continue  # the process went away between the list and the read
            if inp or outp:
                out.append([pid, bool(inp), bool(outp)])
        return out


def main(argv):
    interval = (int(argv[1]) if len(argv) > 1 else 200) / 1000
    try:
        audio = CoreAudio()
        audio.running()
    except (OSError, AttributeError) as e:
        print(json.dumps({"error": f"CoreAudio process objects unavailable: {e}"}), flush=True)
        return 3
    while True:
        print(json.dumps({"at": round(time.time() * 1000), "running": audio.running()}), flush=True)
        ready, _, _ = select.select([sys.stdin], [], [], interval)
        if ready and not sys.stdin.read(1):
            return 0  # stdin closed: the parent is done


if __name__ == "__main__":
    sys.exit(main(sys.argv))
