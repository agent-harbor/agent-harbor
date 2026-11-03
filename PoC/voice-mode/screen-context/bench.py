# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Benchmark of the ways to produce a text summary of the user's screen (macOS).

Stages (README.md has the results and the recommendation):

  window   frontmost app (NSWorkspace) and window titles (CGWindowListCopyWindowInfo)
  ax       Accessibility tree text of the focused window of a terminal, an editor
           and a browser (needs the Accessibility permission)
  capture  window and screen capture: `screencapture`, ScreenCaptureKit,
           CGWindowListCreateImage (needs Screen Recording)
  ocr      Apple Vision VNRecognizeTextRequest, fast/accurate, language correction
           on/off, cold and warm, accuracy against synthetic screenshots (render.py)
  live     OCR of real captures of this machine's screen (latency and size only)
  summary  the compact screen summary and its token count
  chrome   capture + OCR + summary of a Chrome window the bench opens itself (temporary
           profile, a local page with known text; only with --only chrome)

Every measurement runs several times; the table shows median and p90 wall time,
the process CPU time and, on Apple Silicon, the process energy reported by the
kernel (proc_pid_rusage ri_energy_nj; work done in WindowServer, replayd or the
ANE driver is not attributed to this process). Text read from the real screen
is never written to results.json: only its size in characters and tokens.

    ./run.sh                      everything, 5 repetitions
    ./run.sh --reps 9 --only ocr  one stage
    ./run.sh --show-live          also print the live screen summary (stdout only)
"""

from __future__ import annotations

import argparse
import ctypes
import json
import os
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from collections import Counter
from pathlib import Path

HERE = Path(__file__).resolve().parent
CACHE = Path(os.environ.get("SCREEN_CONTEXT_CACHE", Path.home() / ".cache/agent-harbor/voice-poc/screen-context"))

# ---------------------------------------------------------------- measurement

_libc = ctypes.CDLL("/usr/lib/libSystem.B.dylib", use_errno=True)
_RUSAGE_INFO_V6 = 6


class _Timebase(ctypes.Structure):
    _fields_ = [("numer", ctypes.c_uint32), ("denom", ctypes.c_uint32)]


_tb = _Timebase()
_libc.mach_timebase_info(ctypes.byref(_tb))


def rusage(pid: int | None = None) -> dict[str, float]:
    """CPU ms, energy mJ, instructions of a process (rusage_info_v6)."""
    buf = (ctypes.c_uint64 * 128)()
    if _libc.proc_pid_rusage(pid or os.getpid(), _RUSAGE_INFO_V6, ctypes.byref(buf)) != 0:
        return {"cpu_ms": float("nan"), "energy_mj": float("nan")}
    f = list(buf)[2:]  # skip the 16-byte uuid
    to_ms = _tb.numer / _tb.denom / 1e6
    return {
        "cpu_ms": (f[0] + f[1]) * to_ms,
        "energy_mj": f[40] / 1e6,  # ri_energy_nj
        "instructions": float(f[29]),
    }


def measure(fn, reps: int, warmup: int = 0):
    """Run fn reps times; return (stats, last result)."""
    for _ in range(warmup):
        fn()
    walls, cpus, energies, result = [], [], [], None
    for _ in range(reps):
        r0, t0 = rusage(), time.perf_counter()
        result = fn()
        t1, r1 = time.perf_counter(), rusage()
        extra = getattr(result, "child_usage", None) if result is not None else None
        walls.append((t1 - t0) * 1e3)
        cpus.append(r1["cpu_ms"] - r0["cpu_ms"] + (extra or {}).get("cpu_ms", 0.0))
        energies.append(r1["energy_mj"] - r0["energy_mj"] + (extra or {}).get("energy_mj", 0.0))
    return summarize(walls, cpus, energies), result


def pct(xs: list[float], p: float) -> float:
    xs = sorted(xs)
    if not xs:
        return float("nan")
    k = (len(xs) - 1) * p
    lo, hi = int(k), min(int(k) + 1, len(xs) - 1)
    return xs[lo] + (xs[hi] - xs[lo]) * (k - lo)


def summarize(walls, cpus, energies) -> dict:
    return {
        "n": len(walls),
        "wall_ms_median": round(statistics.median(walls), 2),
        "wall_ms_p90": round(pct(walls, 0.9), 2),
        "cpu_ms_median": round(statistics.median(cpus), 2),
        "energy_mj_median": round(statistics.median(energies), 2),
    }


class Out(dict):
    """A stage's output; child_usage adds the cost of a reaped subprocess."""

    child_usage: dict | None = None


def run_child(argv: list[str]) -> tuple[int, dict]:
    """Run a subprocess and read its rusage before reaping it (as a zombie)."""
    p = subprocess.Popen(argv, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    # waitid(P_PID, pid, &info, WEXITED | WNOWAIT): wait for exit, leave it a zombie.
    info = ctypes.create_string_buffer(128)
    _libc.waitid(1, p.pid, info, 0x04 | 0x20)
    usage = rusage(p.pid)
    p.wait()
    return p.returncode, usage


# ---------------------------------------------------------------- tokens

_enc = None


def tokens(text: str) -> int:
    global _enc
    if _enc is None:
        os.environ.setdefault("TIKTOKEN_CACHE_DIR", str(CACHE / "tiktoken"))
        import tiktoken

        _enc = tiktoken.get_encoding("cl100k_base")
    return len(_enc.encode(text, disallowed_special=()))


# ---------------------------------------------------------------- 1. window

def permissions() -> dict:
    import ApplicationServices as AS
    import Quartz

    return {
        "accessibility": bool(AS.AXIsProcessTrusted()),
        "screen_recording": bool(Quartz.CGPreflightScreenCaptureAccess()),
    }


def frontmost_app() -> Out:
    from AppKit import NSWorkspace

    a = NSWorkspace.sharedWorkspace().frontmostApplication()
    return Out(app=a.localizedName(), bundle=a.bundleIdentifier(), pid=a.processIdentifier())


def window_list() -> Out:
    import Quartz

    opts = Quartz.kCGWindowListOptionOnScreenOnly | Quartz.kCGWindowListExcludeDesktopElements
    wins = Quartz.CGWindowListCopyWindowInfo(opts, Quartz.kCGNullWindowID) or []
    rows = [
        {
            "id": int(w["kCGWindowNumber"]),
            "pid": int(w["kCGWindowOwnerPID"]),
            "owner": w.get("kCGWindowOwnerName", ""),
            "title": w.get("kCGWindowName"),
            "layer": int(w.get("kCGWindowLayer", 0)),
            "bounds": dict(w.get("kCGWindowBounds", {})),
        }
        for w in wins
    ]
    return Out(windows=rows)


def front_window() -> Out:
    """Frontmost app plus the title of its top normal window: the cheap context."""
    app = frontmost_app()
    win = next((w for w in window_list()["windows"] if w["pid"] == app["pid"] and w["layer"] == 0
                and w["bounds"].get("Width", 0) > 100 and w["bounds"].get("Height", 0) > 100), None)
    return Out(app=app["app"], bundle=app["bundle"], title=(win or {}).get("title"), window_id=(win or {}).get("id"))


def stage_window(reps: int) -> dict:
    res = {}
    st, app = measure(frontmost_app, reps, warmup=1)
    res["frontmost_app (NSWorkspace)"] = st
    st, wl = measure(window_list, reps, warmup=1)
    wins = wl["windows"]
    st["windows"] = len(wins)
    st["windows_with_title"] = sum(1 for w in wins if w["title"])
    res["window_list (CGWindowListCopyWindowInfo)"] = st
    st, fw = measure(front_window, reps, warmup=1)
    text = f"app: {fw['app']}\nwindow: {fw['title'] or ''}"
    st["output_tokens"] = tokens(text)
    st["title_available"] = fw["title"] is not None
    res["front_window (app + title)"] = st
    return res


# ---------------------------------------------------------------- 2. AX

AX_TEXT_ATTRS = ("AXTitle", "AXValue", "AXDescription", "AXHelp", "AXPlaceholderValue")


def _ax(el, attr):
    import ApplicationServices as AS

    err, val = AS.AXUIElementCopyAttributeValue(el, attr, None)
    return err, val


def ax_snapshot(pid: int, max_nodes: int = 1500, max_depth: int = 40) -> Out:
    """Focused window title, focused element, selected text and visible text of an app."""
    import ApplicationServices as AS

    app = AS.AXUIElementCreateApplication(pid)
    AS.AXUIElementSetMessagingTimeout(app, 0.25)
    err, win = _ax(app, "AXFocusedWindow")
    out = Out(error=int(err), title=None, focused_role=None, selection=None, texts=[], nodes=0)
    if err != 0 or win is None:
        return out
    out["title"] = _ax(win, "AXTitle")[1]
    err, foc = _ax(app, "AXFocusedUIElement")
    if err == 0 and foc is not None:
        out["focused_role"] = _ax(foc, "AXRole")[1]
        sel = _ax(foc, "AXSelectedText")[1]
        out["selection"] = sel if isinstance(sel, str) and sel else None
    stack, seen = [(win, 0)], 0
    while stack and seen < max_nodes:
        el, depth = stack.pop()
        seen += 1
        for attr in AX_TEXT_ATTRS:
            e, v = _ax(el, attr)
            if e == 0 and isinstance(v, str) and v.strip():
                out["texts"].append(v.strip()[:4000])
        if depth < max_depth:
            # Visible children first where the app supports it (lists, tables, web areas).
            e, kids = _ax(el, "AXVisibleChildren")
            if e != 0 or not kids:
                e, kids = _ax(el, "AXChildren")
            if e == 0 and kids:
                stack.extend((k, depth + 1) for k in reversed(list(kids)))
    out["nodes"] = seen
    return out


AX_TARGETS = {
    "terminal": ["com.googlecode.iterm2", "com.apple.Terminal", "com.mitchellh.ghostty"],
    "editor": ["com.microsoft.VSCode", "com.todesktop.230313mzl4w4u92", "com.google.antigravity"],
    "browser": ["com.google.Chrome", "com.apple.Safari"],
}


def running_targets() -> dict[str, tuple[str, int]]:
    from AppKit import NSWorkspace

    apps = {}
    for a in NSWorkspace.sharedWorkspace().runningApplications():
        apps.setdefault(a.bundleIdentifier(), (a.localizedName(), a.processIdentifier()))
    out = {}
    for kind, bundles in AX_TARGETS.items():
        for b in bundles:
            if b in apps:
                out[kind] = (apps[b][0], apps[b][1])
                break
    return out


AX_ERRORS = {0: "success", -25211: "kAXErrorAPIDisabled (no Accessibility permission)",
             -25204: "kAXErrorCannotComplete", -25212: "kAXErrorNoValue",
             -25205: "kAXErrorAttributeUnsupported"}


def stage_ax(reps: int) -> dict:
    res = {"trusted": permissions()["accessibility"]}
    for kind, (name, pid) in running_targets().items():
        st, snap = measure(lambda: ax_snapshot(pid), reps, warmup=1)
        text = "\n".join(snap["texts"])
        st.update(app=name, error=AX_ERRORS.get(snap["error"], snap["error"]), nodes=snap["nodes"],
                  text_chars=len(text), output_tokens=tokens(text) if text else 0,
                  has_selection=snap["selection"] is not None, focused_role=snap["focused_role"])
        res[kind] = st
    return res


# ---------------------------------------------------------------- 3. capture

def capture_screencapture(path: Path, window_id: int | None) -> Out:
    argv = ["/usr/sbin/screencapture", "-x", "-o", "-t", "png"]
    if window_id is not None:
        argv += ["-l", str(window_id)]
    else:
        argv += ["-m"]  # main display only
    rc, usage = run_child(argv + [str(path)])
    out = Out(rc=rc, bytes=path.stat().st_size if path.exists() else 0)
    out.child_usage = usage
    return out


def _wait(register, timeout=10.0):
    ev, box = threading.Event(), {}

    def done(*args):
        box["args"] = args
        ev.set()

    register(done)
    if not ev.wait(timeout):
        raise TimeoutError("ScreenCaptureKit completion handler did not run")
    return box["args"]


def sck_content():
    import ScreenCaptureKit as SCK

    content, err = _wait(lambda h: SCK.SCShareableContent.getShareableContentWithCompletionHandler_(h))
    if err is not None:
        raise RuntimeError(str(err))
    return content


def sck_capture(content, window_id: int | None) -> Out:
    import Quartz
    import ScreenCaptureKit as SCK

    cfg = SCK.SCStreamConfiguration.alloc().init()
    if window_id is not None:
        win = next(w for w in content.windows() if w.windowID() == window_id)
        flt = SCK.SCContentFilter.alloc().initWithDesktopIndependentWindow_(win)
        size = win.frame().size
    else:
        main = Quartz.CGMainDisplayID()  # the display `screencapture -m` captures
        disp = next((d for d in content.displays() if d.displayID() == main), content.displays()[0])
        flt = SCK.SCContentFilter.alloc().initWithDisplay_excludingWindows_(disp, [])
        size = disp.frame().size
    scale = 2
    cfg.setWidth_(int(size.width * scale))
    cfg.setHeight_(int(size.height * scale))
    cfg.setShowsCursor_(False)
    img, err = _wait(lambda h: SCK.SCScreenshotManager.captureImageWithFilter_configuration_completionHandler_(flt, cfg, h))
    if err is not None or img is None:
        raise RuntimeError(str(err))
    return Out(width=Quartz.CGImageGetWidth(img), height=Quartz.CGImageGetHeight(img), image=img)


def cg_window_image(window_id: int) -> Out:
    import Quartz

    fn = getattr(Quartz, "CGWindowListCreateImage", None)
    if fn is None:
        raise RuntimeError("CGWindowListCreateImage is not available")
    img = fn(Quartz.CGRectNull, Quartz.kCGWindowListOptionIncludingWindow, window_id,
             Quartz.kCGWindowImageBoundsIgnoreFraming)
    if img is None:
        raise RuntimeError("CGWindowListCreateImage returned NULL")
    return Out(width=Quartz.CGImageGetWidth(img), height=Quartz.CGImageGetHeight(img), image=img)


def biggest_window() -> dict | None:
    """The largest on-screen normal window: a realistic capture target."""
    wins = [w for w in window_list()["windows"] if w["layer"] == 0 and w["bounds"].get("Width", 0) > 400]
    return max(wins, key=lambda w: w["bounds"]["Width"] * w["bounds"]["Height"], default=None)


def stage_capture(reps: int, tmp: Path) -> tuple[dict, dict[str, Path]]:
    res, files = {"screen_recording": permissions()["screen_recording"]}, {}
    if not res["screen_recording"]:
        res["skipped"] = "no Screen Recording permission: OCR runs on synthetic screenshots only"
        return res, files
    if screen_locked():
        res["skipped"] = "screen is locked: captures are blank"
        return res, files
    win = biggest_window()
    wid = win["id"] if win else None
    res["window_size_pt"] = [win["bounds"]["Width"], win["bounds"]["Height"]] if win else None
    for label, target in [("window", wid), ("display", None)]:
        if label == "window" and wid is None:
            continue
        path = tmp / f"live-{label}.png"
        try:
            st, out = measure(lambda: capture_screencapture(path, target), reps)
            st.update(rc=out["rc"], png_bytes=out["bytes"])
            res[f"screencapture -x {'-l <id>' if target else '-m'} (PNG file, {label})"] = st
            if out["rc"] == 0:
                files[label] = path
        except Exception as e:  # noqa: BLE001
            res[f"screencapture ({label})"] = {"error": repr(e)}
    try:
        st, content = measure(sck_content, reps)
        res["SCShareableContent (enumerate)"] = st
        for label, target in [("window", wid), ("display", None)]:
            if label == "window" and wid is None:
                continue
            st, out = measure(lambda: sck_capture(content, target), reps, warmup=1)
            st["pixels"] = [out["width"], out["height"]]
            res[f"SCScreenshotManager ({label}, in-memory CGImage)"] = st
    except Exception as e:  # noqa: BLE001
        res["ScreenCaptureKit"] = {"error": repr(e)}
    if wid is not None:
        try:
            st, out = measure(lambda: cg_window_image(wid), reps, warmup=1)
            st["pixels"] = [out["width"], out["height"]]
            res["CGWindowListCreateImage (window, deprecated)"] = st
        except Exception as e:  # noqa: BLE001
            res["CGWindowListCreateImage (window, deprecated)"] = {"error": repr(e)}
    return res, files


# ---------------------------------------------------------------- 4. OCR

def load_cgimage(path: Path):
    import Quartz
    from Foundation import NSURL

    src = Quartz.CGImageSourceCreateWithURL(NSURL.fileURLWithPath_(str(path)), None)
    return Quartz.CGImageSourceCreateImageAtIndex(src, 0, None)


def ocr(img, accurate: bool, correction: bool) -> Out:
    import Vision

    req = Vision.VNRecognizeTextRequest.alloc().init()
    req.setRecognitionLevel_(Vision.VNRequestTextRecognitionLevelAccurate if accurate
                             else Vision.VNRequestTextRecognitionLevelFast)
    req.setUsesLanguageCorrection_(correction)
    handler = Vision.VNImageRequestHandler.alloc().initWithCGImage_options_(img, {})
    ok, err = handler.performRequests_error_([req], None)
    if not ok:
        raise RuntimeError(str(err))
    obs = []
    for o in req.results() or []:
        c = o.topCandidates_(1)
        if c:
            bb = o.boundingBox()
            obs.append((1 - bb.origin.y - bb.size.height, bb.origin.x, bb.size.height, c[0].string()))
    return Out(lines=reading_order(obs))


def reading_order(obs) -> list[str]:
    """Group observations into rows (top to bottom), each row left to right."""
    obs.sort(key=lambda o: o[0])
    rows: list[list] = []
    for o in obs:
        if rows and abs(o[0] - rows[-1][0][0]) < 0.5 * o[2]:
            rows[-1].append(o)
        else:
            rows.append([o])
    return ["  ".join(o[3] for o in sorted(r, key=lambda o: o[1])) for r in rows]


WORD = re.compile(r"[A-Za-z0-9_][A-Za-z0-9_.\-/:]*[A-Za-z0-9_]|[A-Za-z0-9_]")
IDENT = re.compile(r"[A-Za-z_][A-Za-z0-9_]{2,}")


def accuracy(truth: list[str], lines: list[str]) -> dict:
    """Bag-of-words recall/precision and identifier recall, order-insensitive."""
    tw, ow = Counter(WORD.findall(" ".join(truth))), Counter(WORD.findall(" ".join(lines)))
    ti, oi = set(IDENT.findall(" ".join(truth))), set(IDENT.findall(" ".join(lines)))
    hit = sum((tw & ow).values())
    return {
        "word_recall": round(hit / max(1, sum(tw.values())), 3),
        "word_precision": round(hit / max(1, sum(ow.values())), 3),
        "identifier_recall": round(len(ti & oi) / max(1, len(ti)), 3),
    }


OCR_CONFIGS = [("fast", False, False), ("fast+lc", False, True), ("accurate", True, False), ("accurate+lc", True, True)]


def cold_ocr(path: Path, accurate: bool, correction: bool) -> dict:
    """First OCR request in a fresh process (models not yet loaded)."""
    code = (
        "import sys,time,json;sys.path.insert(0,%r);t0=time.perf_counter();import bench;"
        "img=bench.load_cgimage(bench.Path(%r));t1=time.perf_counter();r0=bench.rusage();"
        "bench.ocr(img,%r,%r);t2=time.perf_counter();r1=bench.rusage();"
        "print(json.dumps({'import_ms':(t1-t0)*1e3,'ocr_ms':(t2-t1)*1e3,'cpu_ms':r1['cpu_ms']-r0['cpu_ms'],"
        "'energy_mj':r1['energy_mj']-r0['energy_mj']}));import os;os._exit(0)"
    ) % (str(HERE), str(path), accurate, correction)
    out = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True, check=True).stdout
    return json.loads(out.strip().splitlines()[-1])


def stage_ocr(reps: int, cold_reps: int, screens: dict[str, dict]) -> dict:
    res: dict = {"images": {k: v["size"] for k, v in screens.items()}, "cold": {}, "warm": {}}
    imgs = {k: load_cgimage(Path(v["path"])) for k, v in screens.items()}
    probe = screens["editor-2880x1800"]["path"]
    for label, acc, lc in OCR_CONFIGS:
        runs = [cold_ocr(Path(probe), acc, lc) for _ in range(cold_reps)]
        res["cold"][label] = {
            "n": cold_reps,
            "ocr_ms_median": round(statistics.median(r["ocr_ms"] for r in runs), 1),
            "ocr_ms_max": round(max(r["ocr_ms"] for r in runs), 1),
            "cpu_ms_median": round(statistics.median(r["cpu_ms"] for r in runs), 1),
            "energy_mj_median": round(statistics.median(r["energy_mj"] for r in runs), 1),
            "python_import_ms_median": round(statistics.median(r["import_ms"] for r in runs), 1),
        }
    for name, scr in screens.items():
        for label, acc, lc in OCR_CONFIGS:
            st, out = measure(lambda: ocr(imgs[name], acc, lc), reps, warmup=1)
            text = "\n".join(out["lines"])
            st.update(accuracy(scr["truth"], out["lines"]))
            st.update(text_chars=len(text), output_tokens=tokens(text),
                      truth_tokens=tokens("\n".join(scr["truth"])))
            res["warm"][f"{name} {label}"] = st
            scr.setdefault("ocr", {})[label] = out["lines"]
    return res


def pipeline(content, accurate: bool) -> Out:
    """One turn's context, end to end: front window, capture it, OCR, summarize."""
    fw = front_window()
    try:
        img = sck_capture(content, fw["window_id"])["image"]
    except StopIteration:  # window not in the cached SCShareableContent
        img = sck_capture(sck_content(), fw["window_id"])["image"]
    except RuntimeError:  # SCK refuses some windows (-3811); the legacy call still works
        img = cg_window_image(fw["window_id"])["image"]
    lines = ocr(img, accurate, False)["lines"]
    return Out(summary=compact_summary(fw["app"], fw["title"], focus_from_title(fw["app"], fw["title"], lines), lines))


def screen_locked() -> bool:
    import Quartz

    return bool((Quartz.CGSessionCopyCurrentDictionary() or {}).get("CGSSessionScreenIsLocked", False))


def stage_live_ocr(reps: int, files: dict[str, Path]) -> dict:
    res = {}
    if screen_locked():
        return {"skipped": "screen is locked: captures are blank"}
    try:
        content = sck_content()
        for cfg, acc in [("fast", False), ("accurate", True)]:
            st, out = measure(lambda: pipeline(content, acc), reps, warmup=1)
            st["output_tokens"] = tokens(out["summary"])
            res[f"pipeline: front window -> SCK -> OCR {cfg} -> summary"] = st
    except Exception as e:  # noqa: BLE001
        res["pipeline"] = {"error": repr(e)}
    for label, path in files.items():
        img = load_cgimage(path)
        import Quartz

        size = [Quartz.CGImageGetWidth(img), Quartz.CGImageGetHeight(img)]
        for cfg, acc, lc in [("fast", False, False), ("accurate", True, False)]:
            st, out = measure(lambda: ocr(img, acc, lc), reps, warmup=1)
            text = "\n".join(out["lines"])
            summ = compact_summary("(live)", "(live)", None, out["lines"])
            st.update(pixels=size, text_chars=len(text), output_tokens=tokens(text),
                      summary_tokens=tokens(summ))
            res[f"{label} {cfg}"] = st
    return res


# ---------------------------------------------------------------- 6. summary

# The identifier ranking, the focus heuristic and the summary format are the
# conductor's (../conductor/screen.py), so this bench measures exactly what
# the conductor sends. screen.py is standard library only.
sys.path.insert(0, str(HERE.parent / "conductor"))
import screen as conductor_screen  # noqa: E402

STOP = conductor_screen.STOP
HASHLIKE = conductor_screen.HASHLIKE
focus_from_title = conductor_screen.focus_from_title


def identifiers(lines: list[str], limit: int) -> list[str]:
    """Identifier-like tokens, deduplicated, ranked (conductor/screen.py identifiers)."""
    return conductor_screen.identifiers(lines, limit)


def compact_summary(app: str, title: str | None, focus: str | None, lines: list[str],
                    selection: str | None = None, limit: int = 40) -> str:
    """The format the talker and the brain get: a few short fields, one line each."""
    return conductor_screen.compact_summary(app, title, focus, identifiers(lines, limit), selection)


def stage_summary(screens: dict[str, dict]) -> dict:
    res = {}
    samples = {
        "editor-2880x1800": ("Visual Studio Code", "bench.py — screen-context"),
        "terminal-2880x1800": ("iTerm2", "zahary@m1pro: ~/ah/voice-mode — zsh — 180×44"),
        "filelist-2880x1800": ("Finder", "agent-harbor"),
    }
    for name, (app, title) in samples.items():
        lines = screens[name]["ocr"]["accurate"]
        raw = "\n".join(lines)
        for limit in (20, 40, 80):
            s = compact_summary(app, title, focus_from_title(app, title, lines), lines, limit=limit)
            truth_ids = set(identifiers(screens[name]["truth"], 10_000))
            kept = set(identifiers(lines, limit))
            res[f"{name} ids<={limit}"] = {
                "raw_ocr_tokens": tokens(raw),
                "summary_tokens": tokens(s),
                "summary_identifiers_correct": round(len(kept & truth_ids) / max(1, len(kept)), 3),
            }
            if limit == 40:
                res[f"{name} ids<={limit}"]["example"] = s
        res[f"{name} title-only"] = {"summary_tokens": tokens(f"app: {app}\nwindow: {title}")}
    return res


# ---------------------------------------------------------------- 7. Chrome window

CHROME = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
CHROME_TITLE = "screen.py — chrome-probe"


def chrome_page(dirpath: Path, n: int = 34) -> tuple[Path, list[str]]:
    """A harmless local page with known text: a stretch of ../conductor/screen.py
    in a <pre>, titled like an editor tab. Returns its path and the lines drawn."""
    import html

    src = (HERE.parent / "conductor" / "screen.py").read_text().splitlines()
    start = next(i for i, line in enumerate(src) if line.startswith("def identifiers"))
    lines = [line.rstrip() for line in src[start:start + n]]
    page = dirpath / "chrome-probe.html"
    page.write_text(
        "<!doctype html><html><head><meta charset='utf-8'>"
        f"<title>{html.escape(CHROME_TITLE)}</title>"
        "<style>body{margin:16px;background:#fff;color:#1f1f1f}"
        "pre{font:15px/1.35 Menlo,monospace;margin:0}</style></head><body><pre>"
        + html.escape("\n".join(lines)) + "</pre></body></html>\n")
    return page, [line.strip() for line in lines if line.strip()]


def is_blank(img) -> bool:
    """Every sampled pixel is the same (a locked screen gives all-zero, transparent windows)."""
    import Quartz

    data = bytes(Quartz.CGDataProviderCopyData(Quartz.CGImageGetDataProvider(img)))
    bpp = max(1, Quartz.CGImageGetBitsPerPixel(img) // 8)
    step = bpp * 997  # a prime stride: rows and columns both vary
    return len({data[i:i + bpp] for i in range(0, len(data) - bpp, step)}) <= 1


def window_of(pid: int, title: str) -> dict | None:
    return next((w for w in window_list()["windows"] if w["pid"] == pid and w["layer"] == 0
                 and w["title"] == title and w["bounds"].get("Width", 0) > 400), None)


def stage_chrome(reps: int, tmp: Path) -> dict:
    """Capture + OCR + summary of a Chrome window this bench opens itself
    (temporary profile, a local page with known text); no other window is
    captured. Needs Screen Recording and an unlocked screen."""
    res: dict = {"screen_recording": permissions()["screen_recording"], "screen_locked": screen_locked()}
    if not res["screen_recording"]:
        res["skipped"] = "no Screen Recording permission"
        return res
    if not Path(CHROME).exists():
        res["skipped"] = f"{CHROME} not found"
        return res
    page, truth = chrome_page(tmp)
    profile = tmp / "chrome-profile"
    proc = subprocess.Popen([CHROME, f"--user-data-dir={profile}", "--no-first-run", "--no-default-browser-check",
                             "--disable-sync", "--disable-extensions", "--new-window", "--window-size=1400,1000",
                             "--window-position=40,40", page.as_uri()],
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        win = None
        for _ in range(150):  # up to 15 s for the window and its title
            win = window_of(proc.pid, CHROME_TITLE)
            if win:
                break
            time.sleep(0.1)
        if win is None:
            res["skipped"] = "Chrome's window did not appear within 15 s"
            return res
        time.sleep(1.0)  # let the page paint
        wid = win["id"]
        res["window_size_pt"] = [win["bounds"]["Width"], win["bounds"]["Height"]]
        res["truth_lines"] = len(truth)
        probe = cg_window_image(wid)["image"]
        res["capture_blank"] = is_blank(probe)
        if res["capture_blank"]:
            res["skipped"] = ("the capture is blank (every pixel the same)"
                              + ("; the screen is locked, and a locked screen's windows capture blank"
                                 if res["screen_locked"] else ""))
            try:
                sck_capture(sck_content(), wid)
            except Exception as e:  # noqa: BLE001
                res["sck_error"] = str(e)[:300]
            return res
        content = sck_content()
        try:
            st, out = measure(lambda: sck_capture(content, wid), reps, warmup=1)
            st["pixels"] = [out["width"], out["height"]]
            res["SCScreenshotManager (Chrome window, in-memory CGImage)"] = st
            img = out["image"]
        except Exception as e:  # noqa: BLE001 - SCK refused this Chrome window before (-3811)
            res["SCScreenshotManager (Chrome window, in-memory CGImage)"] = {"error": str(e)[:300]}
            img = None
        st, out = measure(lambda: cg_window_image(wid), reps, warmup=1)
        st["pixels"] = [out["width"], out["height"]]
        res["CGWindowListCreateImage (Chrome window, deprecated)"] = st
        img = img or out["image"]
        for label, acc in [("fast", False), ("accurate", True)]:
            st, o = measure(lambda: ocr(img, acc, False), reps, warmup=1)
            text = "\n".join(o["lines"])
            st.update(accuracy(truth, o["lines"]))
            st.update(text_chars=len(text), output_tokens=tokens(text), truth_tokens=tokens("\n".join(truth)))
            res[f"OCR {label} (Chrome window)"] = st

        def chrome_pipeline(accurate: bool) -> Out:
            # As pipeline(), but for this window rather than the frontmost one.
            w = window_of(proc.pid, CHROME_TITLE) or win
            try:
                im = sck_capture(content, w["id"])["image"]
            except (RuntimeError, StopIteration):
                im = cg_window_image(w["id"])["image"]
            lines = ocr(im, accurate, False)["lines"]
            return Out(summary=compact_summary("Google Chrome", w["title"],
                                               focus_from_title("Google Chrome", w["title"], lines), lines),
                       lines=lines)

        for label, acc in [("fast", False), ("accurate", True)]:
            st, o = measure(lambda: chrome_pipeline(acc), reps, warmup=1)
            truth_ids = set(identifiers(truth, 10_000))
            kept = set(identifiers(o["lines"], 40))
            st.update(output_tokens=tokens(o["summary"]),
                      summary_identifiers_correct=round(len(kept & truth_ids) / max(1, len(kept)), 3))
            res[f"pipeline: Chrome window -> capture -> OCR {label} -> summary"] = st
            if acc:
                res["example_summary"] = o["summary"]  # our own page's text, not the user's screen
        return res
    finally:
        proc.terminate()
        try:
            proc.wait(10)
        except subprocess.TimeoutExpired:
            proc.kill()
        shutil.rmtree(profile, ignore_errors=True)


# ---------------------------------------------------------------- 5. VLM

def stage_vlm() -> dict:
    load1 = os.getloadavg()[0]
    ncpu = os.cpu_count() or 1
    mp = subprocess.run(["memory_pressure"], capture_output=True, text=True).stdout
    free = re.search(r"free percentage: (\d+)%", mp)
    free_pct = int(free.group(1)) if free else None
    res = {"load1": round(load1, 1), "cpus": ncpu, "memory_free_pct": free_pct}
    if load1 > ncpu * 0.5 or (free_pct is not None and free_pct < 30):
        res["skipped"] = (f"machine busy (load {load1:.0f} on {ncpu} cores, {free_pct}% memory free); "
                          "a 3B VLM would need ~3 GB and seconds per image, and would perturb every other number")
    else:
        res["skipped"] = "not implemented in this run; see README"
    return res


# ---------------------------------------------------------------- report

def fmt_row(name: str, st: dict) -> str:
    if "wall_ms_median" not in st:
        return f"  {name:<58} {st.get('error') or st.get('skipped') or ''}"
    tok = st.get("output_tokens", "")
    acc = st.get("word_recall")
    extra = f"  recall {acc:.2f} ids {st['identifier_recall']:.2f}" if acc is not None else ""
    for k in ("error", "app", "windows", "windows_with_title", "pixels", "png_bytes", "nodes", "summary_tokens"):
        if k in st:
            extra += f"  {k}={st[k]}"
    return (f"  {name:<58} {st['wall_ms_median']:>9.2f} {st['wall_ms_p90']:>9.2f} "
            f"{st['cpu_ms_median']:>8.2f} {st['energy_mj_median']:>8.2f} {tok!s:>6}{extra}")


def print_table(results: dict) -> None:
    print(f"\n  {'stage':<58} {'med ms':>9} {'p90 ms':>9} {'cpu ms':>8} {'mJ':>8} {'tokens':>6}")
    for stage, body in results.items():
        if stage in ("meta",) or not isinstance(body, dict):
            continue
        print(f"[{stage}]")
        if stage == "summary":
            for name, st in body.items():
                print(f"  {name:<58} raw OCR {st.get('raw_ocr_tokens', '-')!s:>5} tok -> summary "
                      f"{st['summary_tokens']:>4} tok, ids correct {st.get('summary_identifiers_correct', '-')}")
            continue
        for name, st in body.items():
            if isinstance(st, dict) and name not in ("images", "cold", "warm"):
                print(fmt_row(name, st))
            elif not isinstance(st, dict):
                print(f"  {name}: {st}")
        if stage == "ocr":
            for name, st in body["cold"].items():
                print(f"  cold {name:<53} {st['ocr_ms_median']:>9.1f} {st['ocr_ms_max']:>9.1f} "
                      f"{st['cpu_ms_median']:>8.1f} {st['energy_mj_median']:>8.1f}")
            for name, st in body["warm"].items():
                print(fmt_row(name, st))


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--reps", type=int, default=5)
    ap.add_argument("--cold-reps", type=int, default=3)
    ap.add_argument("--only", nargs="*", default=None,
                    choices=["window", "ax", "capture", "ocr", "live", "summary", "vlm", "chrome"])
    ap.add_argument("--out", default=str(HERE / "results.json"))
    ap.add_argument("--show-live", action="store_true", help="print the live summary (never saved)")
    args = ap.parse_args()
    want = lambda s: args.only is None or s in args.only  # noqa: E731

    import render

    results: dict = {"meta": {
        "machine": subprocess.run(["sysctl", "-n", "machdep.cpu.brand_string"], capture_output=True, text=True).stdout.strip(),
        "macos": subprocess.run(["sw_vers", "-productVersion"], capture_output=True, text=True).stdout.strip(),
        "load_at_start": [round(x, 1) for x in os.getloadavg()],
        "reps": args.reps,
        "permissions": permissions(),
        "tokenizer": "tiktoken cl100k_base",
    }}
    tmp = Path(tempfile.mkdtemp(prefix="screen-context-"))
    try:
        screens = render.render_all(CACHE / "screens")
        if want("window"):
            results["window"] = stage_window(args.reps * 4)
        if want("ax"):
            results["ax"] = stage_ax(args.reps)
        files: dict[str, Path] = {}
        if want("capture") or want("live"):
            results["capture"], files = stage_capture(args.reps, tmp)
        if want("ocr") or want("summary"):
            results["ocr"] = stage_ocr(args.reps, args.cold_reps, screens)
        if want("live") and files:
            results["live"] = stage_live_ocr(args.reps, files)
            if args.show_live:
                fw = front_window()
                lines = ocr(load_cgimage(files.get("window") or files["display"]), True, False)["lines"]
                print(compact_summary(fw["app"], fw["title"], None, lines))
        if want("summary") and "ocr" in results:
            results["summary"] = stage_summary(screens)
        if want("vlm"):
            results["vlm"] = stage_vlm()
        if args.only is not None and "chrome" in args.only:  # opens a window: only when asked for
            results["chrome"] = stage_chrome(args.reps, tmp)
        results["meta"]["load_at_end"] = [round(x, 1) for x in os.getloadavg()]
    finally:
        shutil.rmtree(tmp, ignore_errors=True)  # live captures never outlive the run
    print_table(results)
    if args.only is not None and Path(args.out).exists():
        # A partial run updates its stages in the previous results.
        prev = json.loads(Path(args.out).read_text())
        prev.update({k: v for k, v in results.items() if k != "meta"})
        prev.setdefault("meta", {})[f"rerun {' '.join(args.only)}"] = results["meta"]
        results = prev
    Path(args.out).write_text(json.dumps(results, indent=2, default=str) + "\n")
    print(f"\nwrote {args.out}")


if __name__ == "__main__":
    main()
    sys.stdout.flush()
    os._exit(0)
