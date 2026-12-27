# Screen context: what it costs to tell the voice layer what is on screen

<!-- cspell:ignore replayd frontmost -->

The talker and the brain need a short text summary of the user's screen so
they can resolve "this", "that file" and misheard identifiers
(specs/Voice-Channel.md, "Desktop context: active app/window title, capture
mode, screen/window snapshot references, and user-approved OCR/vision
summaries"). This benchmark measures each way of producing that summary on
macOS: latency, CPU, energy, and the size of the text in tokens.

## Running it

```sh
cd PoC/voice-mode/screen-context
./run.sh                        # every stage, 5 repetitions (~10 min on a busy M1 Pro)
./run.sh --reps 9 --only ocr    # one or more stages: window ax capture ocr live summary vlm
./run.sh --show-live            # also print the summary of your real screen (stdout only)
./run.sh --only chrome          # capture + OCR + summary of a Chrome window it opens itself
./run.sh source                 # the conductor's warm screen source (source.py, JSON lines)
```

`run.sh` enters this directory's flake (uv + Python 3.12) when needed and
keeps the venv, the tiktoken file and the rendered screenshots in
`~/.cache/agent-harbor/voice-poc/screen-context/`. `bench.py` prints a table and
writes `results.json`. `render.py` draws the synthetic screenshots used for
OCR accuracy.

`results.json` is the full M1 Pro run below. Single-stage runs on another
machine go to `results/<date>-<host>-<stage>.json` with `--out`, beside the
bench's console output (`.txt`, from the table on). A partial run with the
default `--out` would merge its stages into `results.json` under the M1 Pro
run's machine and replace that run's stage of the same name. `results/README.md`
has each run's time and load, and `check_results.py` checks those files:

```sh
python3 check_results.py results/2026-11-03-m4-chrome.json results/2026-11-03-m4-ax.json \
  --machine "Apple M4 Max" --readme README.md
python3 -m unittest discover -s tests -v   # the checker's tests
```

How it measures:

- Each measurement runs `--reps` times after one warm-up; the table shows the
  median and p90 wall time, the median process CPU time and the median
  process energy (`proc_pid_rusage` `ri_energy_nj`, Apple Silicon). Work done
  for us in other processes (WindowServer, replayd for ScreenCaptureKit) is
  **not** counted, so capture CPU/energy is a lower bound. `screencapture` runs
  as a child, and its own CPU/energy is read before it is reaped.
- Cold OCR is the first request in a fresh process (3 processes).
- Accuracy is measured on synthetic 2880×1800 screenshots with known text: a
  VS Code-like editor (file tree, tabs, highlighted Python with line numbers,
  status bar), a dark terminal (`git log`, a failing `cargo test`) and a
  Finder-like list view; plus a 1600×1000 window crop and a 1× (1440×900)
  downscale of the editor. Metrics are bag-of-words recall/precision and the
  recall of identifiers (`[A-Za-z_][A-Za-z0-9_]{2,}`), order-insensitive.
- Text read from the real screen is never written to `results.json`, only its
  size. Live captures are written to a temporary directory deleted at exit.
- Tokens: tiktoken `cl100k_base` (an approximation for any talker/brain).

## Results (M1 Pro 16 GB, macOS 26.5, 2026-11-02)

**The machine was heavily loaded** (load average 210–235 on 10 cores, from
other agents), so wall times are inflated, often several-fold, and their p90
is noisy. CPU ms is the stable number; wall times on an idle machine will be
much closer to CPU time. The local VLM stage was skipped for that reason.

Displays: built-in 3024×1964, external 2880×5120 (portrait). The "live window"
is the largest window on screen, 1427×2486 pt = 2854×4972 px.

### Stage costs

| Stage                                                    | median ms |  p90 ms |  CPU ms | energy mJ |             output tokens |
| -------------------------------------------------------- | --------: | ------: | ------: | --------: | ------------------------: |
| NSWorkspace frontmost app (cached by AppKit)             |      0.01 |    0.04 |    0.02 |         0 |                         — |
| CGWindowListCopyWindowInfo (102 windows, 89 with titles) |        32 |     462 |      12 |        28 |                         — |
| front window = app + title                               |        40 |     274 |      12 |        27 |                14 (10–28) |
| AX focused window/element/selection/text (no permission) |    0.2–47 | 0.5–239 | 0.1–0.2 |       0.2 | 0 (`kAXErrorAPIDisabled`) |
| `screencapture -x -l <id>` → PNG file (window)           |     1 758 |   2 746 |     221 |       500 |                         — |
| `screencapture -x -m` → PNG file (built-in display)      |     1 726 |   2 808 |     117 |       251 |                         — |
| SCShareableContent enumerate (cacheable)                 |       602 |   1 663 |      77 |       117 |                         — |
| SCScreenshotManager window → CGImage                     |       221 |     288 |     4.6 |         7 |                         — |
| SCScreenshotManager display → CGImage                    |       146 |     356 |     2.8 |       3.5 |                         — |
| CGWindowListCreateImage window → CGImage (deprecated)    |        42 |      49 |     2.4 |       2.7 |                         — |

### OCR (Apple Vision `VNRecognizeTextRequest`), warm

`lc` = `usesLanguageCorrection`. Recall = words found / words drawn;
ids = identifiers found / identifiers drawn.

| Image                        | config      | median ms | p90 ms | CPU ms | energy mJ | tokens | word recall | ids recall |
| ---------------------------- | ----------- | --------: | -----: | -----: | --------: | -----: | ----------: | ---------: |
| editor 2880×1800             | fast        |       275 |    373 |    124 |       272 |    638 |        0.77 |       0.89 |
|                              | fast+lc     |     1 008 |  1 314 |    276 |       597 |    633 |        0.76 |       0.89 |
|                              | accurate    |     1 177 |  3 966 |    519 |     1 057 |    694 |        0.96 |       0.99 |
|                              | accurate+lc |     3 156 |  3 942 |  1 317 |     2 774 |    700 |        0.94 |       0.99 |
| editor window crop 1600×1000 | fast        |       165 |    508 |     66 |       142 |    380 |        0.75 |       0.85 |
|                              | accurate    |     1 625 |  1 983 |    374 |       778 |    421 |        0.96 |       0.99 |
| editor 1× 1440×900           | fast        |       224 |    428 |     94 |       186 |    696 |        0.42 |       0.53 |
|                              | accurate    |     1 342 |  1 589 |    500 |     1 017 |    687 |        0.97 |       1.00 |
| terminal 2880×1800           | fast        |       939 |  1 147 |    179 |       347 |    734 |        0.86 |       0.88 |
|                              | accurate    |     3 231 |  5 359 |    589 |     1 177 |    703 |        0.93 |       0.94 |
| file list 2880×1800          | fast        |       186 |    259 |    110 |       268 |    811 |        0.94 |       0.93 |
|                              | accurate    |     1 179 |  1 291 |    500 |     1 002 |    775 |        0.93 |       0.93 |
| live window 2854×4972        | fast        |       604 |    842 |    336 |       783 |  2 044 |           — |          — |
|                              | accurate    |     5 511 |  9 299 |  1 923 |     3 614 |  2 222 |           — |          — |
| live display 3024×1964       | fast        |       154 |    977 |     74 |       152 |    176 |           — |          — |
|                              | accurate    |       402 |    581 |    273 |       507 |    190 |           — |          — |

Cold (first request in a new process, editor 2880×1800; plus ~1.4 s of Python
imports): fast 3.0 s wall / 383 ms CPU, accurate 3.6 s / 945 ms CPU,
accurate+lc 10.8 s / 1 825 ms CPU. The model load costs about 0.3–0.5 s of
CPU on top of a warm request, so the OCR process must stay warm.

All configurations with language correction are 2–3× more expensive and are
no more accurate on code, terminals or file lists (slightly worse). Text on
these screens is identifiers, not prose.

### Tokens: raw OCR vs the compact summary

Format (one field per line, fields omitted when unknown):

```text
app: Visual Studio Code
window: bench.py — screen-context
focus: screen-context/bench.py:42
visible: cpu_ms energy_mj result bench.py README.md render.py flake.nix time.perf_counter …
```

`visible` holds identifier-like tokens from the OCR text, deduplicated, ranked
by frequency with code-like ones (`snake_case`, `CamelCase`, `a.b`, paths)
first, with keywords, short words and commit-hash-like strings dropped.
`focus` comes from the editor's title and its status bar (`Ln 42, Col 17`)
until AX gives the focused element directly.

| Screen (accurate OCR) | raw OCR tokens | title only | summary ≤20 ids | ≤40 ids | ≤80 ids | ids in summary that are correct |
| --------------------- | -------------: | ---------: | --------------: | ------: | ------: | ------------------------------: |
| editor                |            694 |         13 |              89 |     132 |     179 |                       0.95–0.98 |
| terminal              |            703 |         28 |              71 |     158 |     208 |                       0.93–0.96 |
| file list             |            775 |         10 |              78 |     125 |     149 |                            1.00 |
| live window (huge)    |          2 222 |          — |               — |   ~60 ¹ |       — |                               — |

¹ Live summaries were built with placeholder app/window fields.

### Permissions

| Stage                                                          | Needs                                                                                                                                    | State in this run                                                  |
| -------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------ |
| NSWorkspace frontmost app, activation notifications            | nothing                                                                                                                                  | —                                                                  |
| CGWindowListCopyWindowInfo owner, pid, bounds                  | nothing                                                                                                                                  | —                                                                  |
| CGWindowListCopyWindowInfo **window titles** (`kCGWindowName`) | **Screen Recording** (macOS 10.15+; titles are nil without it)                                                                           | granted: 89/102 windows had titles                                 |
| AX focused window, focused element, selection, text            | **Accessibility** (Privacy & Security → Accessibility) for the responsible app (the terminal running the bench, or the Agent Harbor app) | **not granted**: every call returns `kAXErrorAPIDisabled` (-25211) |
| `screencapture`, ScreenCaptureKit, CGWindowListCreateImage     | **Screen Recording**                                                                                                                     | granted                                                            |
| Vision OCR                                                     | nothing (runs on any image)                                                                                                              | —                                                                  |
| AppleScript (Terminal tab contents, Chrome URL)                | Automation per target app (prompts) — not used                                                                                           | —                                                                  |

The AX stage is implemented (focused window title, focused element role,
`AXSelectedText`, and a depth-first walk over `AXTitle`/`AXValue`/
`AXDescription`, `AXVisibleChildren` first, capped at 1 500 nodes, 0.25 s
messaging timeout) for a terminal (iTerm2), an editor (VS Code, Cursor or
Antigravity) and a browser (Chrome). To measure it, grant Accessibility to the
terminal app that runs `./run.sh` and run `./run.sh --only ax`. The failed
calls above only show that probing for the permission is free.

Other observations:

- ScreenCaptureKit refused the frontmost Chrome window once with
  `SCStreamErrorDomain -3811`; the deprecated `CGWindowListCreateImage` still
  works on macOS 26 and was the cheapest capture (2.4 ms CPU). Production code
  should use SCK and keep the legacy call as a fallback while it exists.
- `screencapture` is 50–100× more CPU than the in-process APIs (process start
  plus PNG encode) and seconds of wall time under load: avoid it.
- With the screen locked, captures are blank and the frontmost app is
  `loginwindow`; the bench skips live stages then.
- `NSWorkspace.frontmostApplication` is only fresh when the process runs an
  AppKit run loop; a real service listens for
  `NSWorkspaceDidActivateApplicationNotification` instead of polling.

## Chrome window (`--only chrome`, VMP-M6)

The bench launches Chrome itself with a temporary profile
(`--user-data-dir` in its temporary directory, deleted afterwards) on a
local page with known text (34 lines of `../conductor/screen.py` in a
`<pre>`, titled `screen.py — chrome-probe`), finds that window by the
process it started, and measures ScreenCaptureKit and
CGWindowListCreateImage on it, Vision OCR fast and accurate with recall
against the page's lines, and the whole pipeline (capture → OCR → the
conductor's summary). No other window is captured, and only that page's
text appears in its results file (`example_summary`).

Mac M4 (Apple M4 Max, macOS 26.5.1), 2026-11-03 14:50:51–14:51:01 UTC, screen
unlocked, 5 repetitions: [`results/2026-11-03-m4-chrome.json`](results/2026-11-03-m4-chrome.json)
(console output: [`results/2026-11-03-m4-chrome.txt`](results/2026-11-03-m4-chrome.txt);
run notes: [`results/README.md`](results/README.md)). **Mac M4 was not idle**: its
1-minute load average was 5.6 at the start and 5.3 at the end (16 cores),
above the 4.0 bar the latency benches use; the operator asked for the run
while the screen was unlocked. Wall times are therefore upper bounds, CPU
time is the steadier number, and recall and token counts do not depend on
load. n = 5 per stage, so the p90 is close to the maximum.

The window was 1400×1000 pt (2800×2000 px), not blank, with 29 non-empty
lines of known text.

| Stage (Chrome window, 2800×2000 px)                   | median ms | p90 ms | CPU ms | energy mJ | tokens | word recall | ids recall |
| ----------------------------------------------------- | --------: | -----: | -----: | --------: | -----: | ----------: | ---------: |
| SCScreenshotManager window → CGImage                  |      35.9 |   39.4 |   0.88 |       2.2 |      — |           — |          — |
| CGWindowListCreateImage window → CGImage (deprecated) |      13.1 |   13.5 |   0.39 |       0.9 |      — |           — |          — |
| OCR fast                                              |      34.7 |   37.1 |   33.6 |       144 |    506 |        0.83 |       0.94 |
| OCR accurate                                          |       187 |    189 |    194 |       806 |    482 |        0.97 |       1.00 |
| pipeline: capture → OCR fast → summary                |      79.7 |   90.5 |   37.9 |       170 |    107 |           — |          — |
| pipeline: capture → OCR accurate → summary            |       246 |    254 |    201 |       830 |    105 |           — |          — |

Word precision: fast 0.77, accurate 0.96. The page's own text is 422
tokens; the summary is about 105. Of the 40 identifiers in the summary,
0.95 were on the page with accurate OCR and 0.60 with fast OCR.

What this run supports:

- Capture is cheap next to OCR: under 1 ms of CPU for either API against
  194 ms for accurate OCR. ScreenCaptureKit captured the window this time;
  the deprecated call was again faster in wall time (13 vs 36 ms).
- Accurate OCR is the one that is good enough for code: it found every
  identifier on the page, and 95 % of the identifiers in the summary were
  real. Fast OCR is about 6× cheaper in CPU, but it missed about 6 % of the
  identifiers, and 40 % of the identifiers it put in the summary were
  not on the page. This agrees with recommendation 4 below.
- The whole per-turn pipeline with accurate OCR cost about 0.2 s of CPU and
  0.8 J here, and about 0.25 s of wall time even on a loaded Mac M4. It finishes
  well inside an utterance, so starting it at speech onset adds no latency.
  The M1 Pro numbers above were taken on other images and under far heavier
  load, so no per-machine speed-up is claimed from the two runs.

## Accessibility text (`--only ax`, VMP-M6)

Mac M4, 2026-11-03 14:53:05–14:53:08 UTC, 5 repetitions:
[`results/2026-11-03-m4-ax.json`](results/2026-11-03-m4-ax.json) (console
output: [`results/2026-11-03-m4-ax.txt`](results/2026-11-03-m4-ax.txt)).
The operator consented to the bench reading the focused windows of the
running terminal, editor and browser. `AXIsProcessTrusted()` was true and
every call returned `success`. **Mac M4 was not idle** here either: `uptime`
gave a 1-minute load of 4.75 just before the run and 5.09 just after, and
the bench recorded 5.1 at both ends (it reads the load after entering the
dev shell). Only timings, counts, the app names and the focused element's
role are stored. The text read is never written, so neither the file nor
this README holds any of it.

| Target (focused window) | median ms | p90 ms | CPU ms | energy mJ | AX nodes | text chars | tokens | focused role |
| ----------------------- | --------: | -----: | -----: | --------: | -------: | ---------: | -----: | ------------ |
| terminal (iTerm2)       |      3.06 |   3.30 |   0.96 |       3.4 |       19 |        807 |    265 | `AXTextArea` |
| editor (Cursor)         |      1.86 |   2.00 |   0.74 |       2.5 |       12 |         77 |     16 | none         |
| browser (Google Chrome) |      10.5 |   11.8 |   3.78 |      12.0 |       63 |      1 916 |    578 | none         |

No target had a selection.

What this run supports:

- Reading the AX tree is 50–270× cheaper in CPU than the accurate OCR
  pipeline (0.7–3.8 ms against 201 ms) and 70–340× cheaper in energy. It
  needs no pixels and no Screen Recording.
- Coverage depends on the app. iTerm2 exposes its text area: 807
  characters, the focused element and its role. Chrome exposed 1 916
  characters of its focused window. Cursor exposed only 12 nodes and 77
  characters and no focused element, so its editor text did not come
  through AX in this run. Electron apps such as Cursor are known to build
  the accessibility tree of their web content only when an assistive client
  asks for it (`AXManualAccessibility`). The bench does not ask, so this is
  untested here.
- AX recall is **not** measured. The text came from the operator's own
  windows, which have no known truth, and it is not stored. AX and OCR were
  not run on the same window, so this run does not compare their recall.

## Screen source for the conductor (`source.py`)

`../conductor/screen.py` (`HelperSources`, `--screen mac`) runs
`./run.sh source`: a warm process in this directory's environment, JSON
lines on stdin and stdout (ops `window`, `ocr`, `permissions`). It applies
the recommendation below: the front window from CGWindowListCopyWindowInfo
(front to back; fresh without an AppKit run loop, unlike NSWorkspace),
ScreenCaptureKit with CGWindowListCreateImage as fallback, Vision OCR
accurate without language correction, kept warm, and no OCR when the window
and a hash of its pixels are unchanged. A locked screen or a blank capture
is an error, not empty text. The identifier ranking and the summary format
are the conductor's (`screen.identifiers`, `screen.compact_summary`), which
this bench now imports: they changed in two details since the results
above (kebab-case counts as code-like, and tokens over 80 characters are
dropped).

## Recommendation

**Cheapest pipeline that is good enough:**

1. **Always, event-driven (≈0 cost):** app + window title, refreshed on
   `NSWorkspaceDidActivateApplicationNotification` and, once Accessibility is
   granted, `kAXFocusedWindowChangedNotification` / `kAXTitleChangedNotification`.
   10–30 tokens. Editor titles already carry the file and project. A
   CGWindowList query costs 12 ms CPU per call with ~100 windows, so polling
   it at 1 Hz would cost ~1% of a core: use notifications, and query only the
   front window when needed.
2. **With Accessibility (measured on Mac M4, "Accessibility text" above):**
   focused element role, `AXSelectedText`, and the focused text area's value
   around the cursor. This gives the selection and the exact identifiers
   without pixels, for 1–4 ms of CPU against about 200 ms for OCR. It worked
   for iTerm2 and Chrome. Cursor gave almost nothing (77 characters), so
   editors built on Electron still need OCR unless their accessibility tree
   can be switched on. AX recall against known text is not measured yet.
3. **Before each user turn:** when VAD detects speech start, capture the front
   window in memory (SCK, CGWindowListCreateImage fallback; 3–5 ms CPU) and
   run Vision OCR **accurate, language correction off**, in a process that
   stays warm. Cost on a typical window: 0.4–0.6 s CPU, ≈1 J, which finishes
   while the user is still speaking (an utterance lasts 1–5 s), so it adds no
   latency on an idle machine. Skip OCR when the window id and a cheap image
   hash are unchanged since the last turn. Send the compact summary with ≤40
   identifiers: **≈60–160 tokens per turn** instead of 700–2 200 raw.
4. **Do not use `.fast` for code**: it is 3–5× cheaper but misses 11–15 % of
   identifiers on code and terminals, and falls apart at 1× resolution (0.53
   identifier recall). `.fast` is fine for file lists and prose. Crop to the
   window rather than the display: OCR cost scales with pixels (the huge
   portrait window cost 1.9 s CPU accurate).
5. **Not periodic.** Periodic accurate OCR every 2 s would cost ~0.5 W average
   and almost all of it would be wasted; per-turn OCR at one turn per 10 s
   averages ~0.1 W, and zero while nobody talks.
6. **VLM summary:** not measured (machine overloaded). Even a 3B MLX VLM needs
   ~3 GB of memory and seconds per image; OCR + identifiers already covers the
   "resolve this identifier" use case. A VLM is only worth it on demand ("what
   am I looking at?"), never per turn.

**Expected cost per turn** (front window, event-driven title + per-turn
accurate OCR): ~0.5 s CPU, ~1 J, 0 added latency if started at speech onset,
~100 tokens of context.
