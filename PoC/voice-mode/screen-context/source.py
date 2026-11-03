# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The conductor's screen source: a warm process that reads the front window
and OCRs it (../conductor/screen.py HelperSources; README.md "Screen source").

JSON lines on stdin, one reply line each on stdout:

  {"op": "window"}                  -> {"window": {"app", "bundle", "pid", "title", "window_id"} | null,
                                        "locked": bool}
  {"op": "ocr", "window_id": N}     -> {"lines": [...], "unchanged": bool, "ms": float}
  {"op": "permissions"}             -> {"accessibility": bool, "screen_recording": bool}
  anything that fails               -> {"error": "..."}

It uses the bench's measured choices (README.md "Recommendation"): the front
window from CGWindowListCopyWindowInfo (ordered front to back, fresh without
an AppKit run loop), ScreenCaptureKit with CGWindowListCreateImage as the
fallback, Vision OCR accurate without language correction, kept warm in
this process, and no OCR when the window and a hash of its pixels are what
they were. A locked screen or a blank capture is an error, not empty text.
Text it reads goes only to the conductor, never to a file.

    ./run.sh source
"""

from __future__ import annotations

import hashlib
import json
import sys
import time

import bench

# Owners whose layer-0 windows are not the user's front window.
NOT_FRONT = {"Window Server", "Dock", "Control Center", "Notification Center", "SystemUIServer"}


def front_window() -> dict | None:
    """The topmost normal window (layer 0, larger than 100×100 pt)."""
    import Quartz

    opts = Quartz.kCGWindowListOptionOnScreenOnly | Quartz.kCGWindowListExcludeDesktopElements
    for w in Quartz.CGWindowListCopyWindowInfo(opts, Quartz.kCGNullWindowID) or []:
        b = w.get("kCGWindowBounds", {})
        if (int(w.get("kCGWindowLayer", 0)) == 0 and b.get("Width", 0) > 100 and b.get("Height", 0) > 100
                and w.get("kCGWindowOwnerName") not in NOT_FRONT):
            return {"app": w.get("kCGWindowOwnerName"), "pid": int(w["kCGWindowOwnerPID"]),
                    "title": w.get("kCGWindowName"), "window_id": int(w["kCGWindowNumber"])}
    return None


def pixel_digest(img) -> str:
    """A cheap hash of a strided sample of the image (enough to tell a changed window)."""
    import Quartz

    data = bytes(Quartz.CGDataProviderCopyData(Quartz.CGImageGetDataProvider(img)))
    return hashlib.blake2b(data[::61], digest_size=16).hexdigest()


class Source:
    def __init__(self):
        self.content = None  # SCShareableContent, refreshed when a window is missing from it
        self.last: dict[int, tuple[str, list[str]]] = {}  # window id -> (digest, lines)

    def capture(self, window_id: int):
        try:
            if self.content is None:
                self.content = bench.sck_content()
            try:
                return bench.sck_capture(self.content, window_id)["image"]
            except StopIteration:  # a window newer than the cached content
                self.content = bench.sck_content()
                return bench.sck_capture(self.content, window_id)["image"]
        except Exception:  # noqa: BLE001 - SCK refuses some windows (-3811); the legacy call still works
            return bench.cg_window_image(window_id)["image"]

    def handle(self, req: dict) -> dict:
        op = req.get("op")
        if op == "permissions":
            return bench.permissions()
        if op == "window":
            locked = bench.screen_locked()
            return {"window": None if locked else front_window(), "locked": locked}
        if op == "ocr":
            if bench.screen_locked():
                return {"error": "the screen is locked: captures are blank"}
            wid = int(req["window_id"])
            t0 = time.perf_counter()
            img = self.capture(wid)
            if bench.is_blank(img):
                return {"error": "blank capture (no Screen Recording permission, or the window is not drawn)"}
            digest = pixel_digest(img)
            prev = self.last.get(wid)
            if prev and prev[0] == digest:
                return {"lines": prev[1], "unchanged": True, "ms": round((time.perf_counter() - t0) * 1e3, 1)}
            lines = bench.ocr(img, True, False)["lines"]
            self.last = {wid: (digest, lines)}  # only the latest window: no screen text piles up here
            return {"lines": lines, "unchanged": False, "ms": round((time.perf_counter() - t0) * 1e3, 1)}
        return {"error": f"unknown op {op!r}"}


def main() -> None:
    src = Source()
    for line in sys.stdin:
        try:
            reply = src.handle(json.loads(line))
        except Exception as e:  # noqa: BLE001 - the conductor gets every failure as an error reply
            reply = {"error": f"{type(e).__name__}: {e}"[:500]}
        sys.stdout.write(json.dumps(reply, default=str) + "\n")
        sys.stdout.flush()


if __name__ == "__main__":
    main()
