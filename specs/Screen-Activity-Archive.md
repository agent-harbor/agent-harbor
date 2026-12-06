<!-- cspell:words screenpipe Recall's ukg Rewind's SSIM keyframes keyframe denylist VBS ScreenCaptureKit DXGI ddagrab pipewire wlr screencopy guiassert fdinfo VAAPI vaapi libx264 smaps rollup PSS Xvfb DKMT veryfast WHATWG unredacted ramfs Mullvad privatebrowsing -->

# Screen Activity Archive

> **Status:** ☐ Proposed (2026-10-20). The layer-1 capture building blocks
> are implemented on Linux (SDS15, `crates/ah-screen-activity`, `ah desktop
snapshot`): the accessibility snapshot with its OCR fallback, change
> detection and pixel-only window detection over GuiAssert's vision verbs, and
> the exclusions applied inside them
> ([as implemented](#capture-building-blocks-as-implemented-sds15)); the macOS
> and Windows native readers are written but not yet compiled or run.
> The capture cost is measured on Linux (SDS14, `just bench-screen-capture`;
> macOS and Windows pending), and the GuiAssert integration and the default
> sampling parameters are decided from it ([Capture cost](#capture-cost-sds14)).
> Its requirements are `[status:proposed]` until the developer confirms them.
> Key custody, which this spec shares with the other sensitive stores, is in
> [Sensitive-Store-Key-Custody.md](Sensitive-Store-Key-Custody.md).

## Overview

A screen activity archive is a searchable record of what was on a screen:
which applications and windows were shown, the text they displayed, and
periodic images of them. Rewind (macOS) and Microsoft Recall (Windows) made
the idea familiar. Agent Harbor needs the same machinery for several reasons
of its own, so this spec defines it once, as layered building blocks, and
uses it for five cases:

1. **Agent-friendly screen reading.** Desktop automation already has to turn
   a screen into something an agent can read cheaply
   ([Computer-Use.md § Accessibility-First, Visual-Fallback](Computer-Use/Computer-Use.md#accessibility-first-visual-fallback)).
2. **Computer vision.** GuiAssert (the GuiAssert repository, Nim) already
   segments a recording into distinct visual states by SSIM
   (`video_analysis.nim`), detects windows and their text from pixels alone
   (`vision_windows.nim`), captures stills (`screen_capture.nim`) and runs
   OCR with word boxes (`ocr.nim`).
3. **Archives of agent desktop sessions.** Agents run desktop work in
   background sessions. Their users want a reviewable record of what each
   agent did, and future sessions benefit from it as context.
4. **Organization-mandated monitoring.** A team manager may be required to
   keep a full record of activity on company machines.
5. **Personal recall.** An end user may want a Rewind/Recall-like memory of
   their own screen, searched by a local agent.

The archive is a **sensitive data source** in the sense of
[Sensitive-Data-Sources.md](Sensitive-Data-Sources.md): a new source kind,
`screen-activity`, that a session either has or doesn't, under the same
grants, LLM governance, sandbox hiding, daemon authentication, read budgets,
step-up, masking and audit. This spec adds what is specific to screen
capture: the capture pipeline, the trust modes, the storage format and the
search over it.

## Implementation Status

| Component                                            | Status | Notes                                                                                                                                        |
| ---------------------------------------------------- | ------ | -------------------------------------------------------------------------------------------------------------------------------------------- |
| Screenshots, recording, OCR for agent sessions       | ⚠     | `ah desktop screenshot`, `ah desktop ocr`, session recording ([Computer-Use.md](Computer-Use/Computer-Use.md)); not an archive               |
| GuiAssert vision (segmentation, window detection)    | 🚧     | Through the binding (GA4): `ChangeDetector`, `segment_states` and `detect_windows` in `crates/ah-screen-activity`; awaits review             |
| Capture building blocks (`ah desktop snapshot`)      | 🚧     | SDS15: snapshot, OCR fallback, exclusions, redacted change and window detection on Linux; macOS and Windows readers not yet compiled         |
| Capture cost benchmark (`just bench-screen-capture`) | 🚧     | `crates/ah-screen-capture-bench` (SDS14): Linux measured over the full hour; macOS and Windows pending ([Capture cost](#capture-cost-sds14)) |
| Sealed-to-public-key write path                      | ☐      | Planned for history and `.ahr` recordings in SDS4; reused here                                                                               |
| Capture tool, archive store, search, trust modes     | ☐      | This spec                                                                                                                                    |

## Authoritative Requirements

`[status:proposed]`: drafted from the developer's request of 2026-10-20 and
awaiting confirmation.

### SAA-AREQ1: Capture is off until its owner opts in, per trust mode

Nothing is captured until the person who owns the archive turns capture on
for that mode: the user for personal recall, the user or the launch for an
agent session's archive, the organization for monitoring. Observed: on a fresh
install no capture process runs and no archive file exists. Enabling one mode
does not enable another.

### SAA-AREQ2: Monitoring is never covert

When an archive is being captured for anyone other than the person at the
screen (organization monitoring), a persistent indicator the monitored person
can see says so, and the person can see the policy that governs it.
Observed: with monitoring on, the indicator is present on every display and
in the system tray or menu bar. Disabling it ends capture instead of hiding it.

### SAA-AREQ3: Text first, pixels second

The capture prefers structured content (the accessibility tree, window and
application metadata, URLs) and falls back to images plus OCR or computer
vision only where structured content is missing or insufficient, mirroring the
accessibility-first rule of desktop automation. Observed: an archive entry for
an accessible application carries its text and element structure without OCR.
OCR output appears only for windows that expose no usable text.

### SAA-AREQ4: The capture path cannot read the archive

The process that captures and writes the archive holds only a public key.
Reading the archive needs the private key, which the capture path never has.
Observed: a compromised capture process, or malware that takes over its
memory, can append to the archive but cannot decrypt anything already
written, including its own earlier output.

### SAA-AREQ5: Sensitive content is excluded before it is stored

Password fields, private-browsing windows, DRM-protected surfaces, the
applications and sites on a deny list, and any period the user paused are
never written to the archive, not even encrypted. Observed: a capture during
which a password is typed and a private window is open contains neither the
password nor any frame or text from the private window.

### SAA-AREQ6: The archive is a sensitive data source

Reads go through the daemon and obey every control of
[Sensitive-Data-Sources.md](Sensitive-Data-Sources.md) (SDS-AREQ1 to
SDS-AREQ8). Observed: an agent session without a `screen-activity` grant gets
nothing from it on any path, and a granted one gets masked, budgeted,
audited results.

### SAA-AREQ7: Search runs where the key is

Decryption and search happen only in a component that holds the read key:
the user's daemon after unlock, or a remote key holder that has proved its
identity (see the custody spec). Observed: an archive copied to another
machine, or hosted by a holder that never received the key, can be stored and
returned but not searched.

### SAA-AREQ8: Retention is bounded and enforced

Every archive has a retention limit, by age and by size, and deletes what
falls outside it. Organization archives follow the organization's retention
policy, and the user can see it. Observed: entries older than the limit are
gone from disk after the next sweep, including their images and index rows.

### SAA-AREQ9: The archive cannot launder Agent Harbor content past its controls

Agent Harbor's own windows (the Electron GUI, the WebUI in any browser tab
served by the daemon, the TUI's terminal window) display content that is
itself a sensitive data source, governed by read budgets and masking. By
default the archive excludes those windows, exactly like a password field. A
user who opts to archive them gets entries that carry the sensitivity of the
source they came from: they are readable only by principals that could read
that source, and they are charged to that source's budget. Observed: with
default settings, a capture of the WebUI showing a chat transcript contains no
text or pixels of the transcript. With the opt-in, an agent session that holds
a `screen-activity` grant but no `llm-chat-history` grant cannot find the
transcript through the archive.

## Design

### Layers

```text
 4. Search          FTS over captured text, optional embeddings, time/app filters
 3. Secure storage  append-only sealed chunks, index, retention, key custody
 2. Capture tool    a daemon-managed recorder for a desktop: the user's or an agent's
 1. Building blocks screenshots, video, accessibility snapshots, OCR, CV segmentation
```

Each layer is usable on its own. Desktop automation uses layer 1 alone.
Agent-session archives use layers 1 to 3 and expose layer 4 to later
sessions. Personal recall and organization monitoring use all four.

### Layer 1: capture building blocks

These extend what `ah desktop` already has
([Computer-Use.md § Convenience Subcommands](Computer-Use/Computer-Use.md#convenience-subcommands)):

- **Accessibility snapshot:** the focused window's accessibility tree
  (AT-SPI, UI Automation, NSAccessibility) reduced to visible text, roles and
  bounds, plus application id, window title and, for browsers, the URL.
- **Stills and video:** the existing per-platform backends (ScreenCaptureKit
  or `avfoundation` on macOS, Desktop Duplication / `ddagrab` on Windows,
  `wlr-screencopy` / PipeWire on Linux).
- **Change detection:** frame-to-frame similarity (SSIM, as in GuiAssert's
  `video_analysis.nim`) decides when the screen has changed enough to record a
  new state. An unchanged screen produces no new entry. A frame is compared
  with the last keyframe through GuiAssert's `vision-compare --tiles 4x4`, and
  is a new state when `1 - SSIM` of its most-changed tile exceeds the threshold
  (default 0.1, kept after SDS14 measured it; see [Capture cost](#capture-cost-sds14)); a recording is
  split by `vision-segment` under the same threshold.
- **Vision fallback:** OCR with word boxes, and pixel-only window detection
  (GuiAssert's `vision_windows.nim`) for surfaces with no accessibility data
  (remote desktops, games, canvas apps, recorded video).

GuiAssert is Nim and Agent Harbor is Rust. Agent Harbor calls GuiAssert as a
separate program over its fixed JSON contract (one process per verb, or the
`guiassert serve` daemon); the vision verbs this archive needs are mapped in
[Computer-Use/GuiAssert-Substrate.md](Computer-Use/GuiAssert-Substrate.md).
A capture loop uses the `guiassert serve` daemon, restarted after a bounded
number of requests; that decision and its measurements are in
[Capture cost](#capture-cost-sds14).

### Layer 2: the capture tool

A capture session belongs to the daemon and records one desktop: the user's
console session, or an agent's isolated desktop session
([Computer-Use.md § Isolated Agent Desktop Sessions](Computer-Use/Computer-Use.md#isolated-agent-desktop-sessions)).
For each change it writes an **entry**:

- time, application id, window title, URL when known, display;
- extracted text (from accessibility, or OCR when needed) with element
  bounds;
- a keyframe image when the change is visual, or a diff against the last
  keyframe when that is smaller;
- for agent sessions: the session id, and the agent action that preceded the
  change (from the automation log), so a reviewer can see cause and effect.
- when the user has opted to archive Agent Harbor's own windows
  (SAA-AREQ9): the data source the window shows (`llm-chat-history`, a
  session's history, and so on), taken from the window's identity, not from
  its text. An entry with no source label is plain screen activity.

Exclusions are applied **before** an entry is formed (SAA-AREQ5): secure text
fields (the accessibility role, and the OS secure-input state on macOS),
private and incognito windows, surfaces the OS marks as protected (DRM, or
windows that opt out of capture), the deny list, pause, and Agent Harbor's
own windows (SAA-AREQ9; identified by process code identity and, for the
WebUI, by the daemon's origin in the browser's URL). An excluded
region is blacked out in the image and dropped from the text, and the entry
records only that an exclusion happened.

Sampling adapts to activity: entries are written on change, not at a fixed
rate, with a ceiling on frequency and a keyframe at least every N minutes of
activity so a diff chain never grows without bound. A pipeline's first entry
is a keyframe (for the accessibility pipeline, a full snapshot), and so is
the first change N minutes or more after the last keyframe. The interval
bounds how long after its keyframe a diff can be, not the age of the last
keyframe: an unchanged screen writes nothing, keyframes included, so on an
idle screen the last keyframe may be older than N minutes, and the keyframe
count of a measured hour depends on when changes came. The defaults, chosen
from the SDS14 measurements, are in [Capture cost](#capture-cost-sds14)
(§ "Default sampling parameters").

### Capture cost (SDS14)

Measured with `just bench-screen-capture` (`crates/ah-screen-capture-bench`).
The JSON and Markdown report of the run below is kept in
`crates/ah-screen-capture-bench/reports/`.

**Method.** A scripted hour of desktop activity
(`crates/ah-screen-capture-bench/fixtures/activity-hour.json`: typing,
reading and scrolling, a chat receiving messages, page switching, modal
dialogs, five minutes of an animated pixels-only surface standing in for a
video, and eight minutes of idle) is expanded deterministically into a
timeline (911 events; SHA-256
`273d1288db013ebb231f993dd6848879a87458f66ae6273f74d420bc83b13449`, pinned by a
test) that a GTK 4 fixture app replays inside an agent desktop session: a
private GuiAssert `headless` session with its own Xvfb, D-Bus and AT-SPI
buses. Every report names the timeline digest, so reports are comparable only
when it matches. A baseline run replays the timeline with no capture; then
each pipeline runs alone, in a fresh session, over the same replay. A
pipeline's CPU is `getrusage(RUSAGE_CHILDREN)` of its worker process and
everything it spawned (`guiassert serve`, `ffmpeg`); "session-side" CPU is
what the session's own processes (display server, accessibility bus, window
manager, the app) used beyond the baseline's, for example the app answering
accessibility queries. Memory is the PSS of the worker's process tree, GPU is
DRM fdinfo engine time ([drm-usage-stats](https://docs.kernel.org/gpu/drm-usage-stats.html)),
bytes are the stored records before encryption. `--duration` shortens a run
for tests and CI by compressing every phase by the same factor with its
event rates unchanged; additive figures are then scaled linearly to an hour,
and the report states the factor. That scaling is approximate, because a
compressed phase builds less content than the full one (a shorter chat, a
shorter document): in a 5-minute run on the same host, `a11y` came out at
124 CPU-s per hour against the full hour's 224, and `a11y`, `ssim` and
`video` stored 29–38 % less per hour, while `ssim` and `video-hw` CPU were
within 6 % (`video` CPU 18 % high). The figures below are therefore from full-hour runs, except
where marked.

**Linux results** (2026-10-26; Intel Core i9-13900K, 32 logical CPUs,
Intel UHD Graphics 770 (i915); kernel 6.18; GuiAssert 0.1.0; 1280x800; full
hour per pipeline, factor 1.00; one sample a second for `a11y` and `ssim`;
video at 2 fps). Battery: not applicable, the host has none (the benchmark
reads `/sys/class/power_supply` and reports whole-system drain against the
baseline on a discharging laptop).

| Pipeline                                   | CPU per hour | Of one core | Of which session-side | Mean / peak PSS | GPU                                      | Stored per hour | Entries per hour              |
| ------------------------------------------ | ------------ | ----------- | --------------------- | --------------- | ---------------------------------------- | --------------- | ----------------------------- |
| Accessibility snapshots on change (`a11y`) | 224 CPU-s    | 6.2 %       | 103 CPU-s             | 41 / 78 MiB     | not used                                 | 0.54 MiB        | 916 (11 full, 905 deltas)     |
| SSIM-gated keyframes plus diffs (`ssim`)   | 645 CPU-s    | 17.9 %      | 6 CPU-s               | 153 / 301 MiB   | not used                                 | 35.9 MiB        | 631 (12 keyframes, 619 diffs) |
| Continuous video, libx264 (`video`)        | 72 CPU-s     | 2.0 %       | 4 CPU-s               | 374 / 383 MiB   | not used                                 | 21.6 MiB        | —                             |
| Continuous video, VAAPI H.264 (`video-hw`) | 47 CPU-s     | 1.3 %       | 6 CPU-s               | 63 / 74 MiB     | render 11.9 s, video 7.4 s busy per hour | 9.9 MiB         | —                             |

The same `ssim` pipeline at one sample every 5 s, in a shortened run (10 minutes of the hour's mix, scaled by 6.00 to an hour; same host, same day): **134 CPU-s per hour (3.7 % of a core)**, 144 / 287 MiB PSS, **27.5 MiB** and 342 entries (18 keyframes, 324 diffs) per hour. A second 10-minute run in the SDS14 review measured 148 CPU-s (4.1 %), 27.6 MiB and 342 entries per hour. Its CPU figure carries over to an hour, since a sample's cost does not depend on what is on screen; its stored bytes are probably low (see the method above).

Per sample, `a11y` spends 44 ms (mean wall) in `tree --focused`; half of its
cost is the application and the accessibility bus answering the query.
`ssim` spends 118 ms in `screenshot` (GuiAssert grabs the frame and encodes a
PNG) and 64 ms in `vision-compare`; encoding a diff or keyframe takes 9 ms.
Of `ssim`'s 3599 comparisons, the number whose most-changed tile scored above
each threshold was: 0.02: 1552, 0.05: 1255, **0.1: 630**, 0.15: 521, 0.2: 505,
0.3: 485. The sweep is read from the one run gated at 0.1, whose scores are
against the last state that gate kept, so the counts for other thresholds
approximate how many states those thresholds would keep rather than measure
it. No sample overran its interval, and the fixture app applied all 911
events in every run (mean lateness at most 2.3 ms).

**GuiAssert transport** (50 calls per verb; CPU includes process start-up):

| Verb                         | CLI: wall / CPU per call | `serve`: wall / CPU per call | `serve` memory kept per call |
| ---------------------------- | ------------------------ | ---------------------------- | ---------------------------- |
| `version`                    | 43 / 39 ms               | 5.6 / 2.0 ms                 | 1.3 MiB                      |
| `tree --focused`             | 66 / 53 ms               | 26 / 17 ms                   | 3.3 MiB                      |
| `screenshot`                 | 137 / 125 ms             | 112 / 104 ms                 | 11.1 MiB                     |
| `vision-compare --tiles 4x4` | 94 / 90 ms               | 55 / 53 ms                   | 12.1 MiB                     |

GuiAssert 0.1.0's `serve` daemon keeps memory from every request and never
returns it
([issue](../issues/2026-10-26-guiassert-serve-keeps-memory-from-every-request.org)).
At one screenshot and one comparison a second that is about 80 GiB an hour,
so the benchmark restarts the daemon every 20 requests (`--serve-max-requests`);
the figures above include those restarts (179 for `a11y`, 359 for `ssim`).

**Other platforms.** macOS and Windows are pending measurement. The
benchmark's fixture app (GTK 4), process sampler (`/proc`) and video input
(`x11grab`) are Linux-only, and on other platforms it reports every pipeline
as `pending-platform` without numbers. Measuring them needs an agent desktop
session there, a native fixture app replaying the same timeline (AppKit,
WPF), the per-platform accounting (`proc_pid_rusage` and IOKit on macOS, job
objects and D3DKMT statistics on Windows) and the `avfoundation` /
`ddagrab` inputs. Until then the defaults below are Linux-derived.

#### Decision: GuiAssert integration

**Subprocess, through a long-lived `guiassert serve` daemon** (the existing
binding, `crates/ah-desktop-guiassert`), restarted after a bounded number of
requests until GuiAssert stops retaining memory per request; one process
per verb (the CLI) remains for one-shot calls. Neither a Rust port nor a
native library is adopted. The reasons, from the measurements:

- The transport is not where the time goes. Over `serve` a verb costs about
  2 ms of CPU more than its own work (`version`), against about 39 ms for a
  process per verb. A port or a linked library could remove at most those
  2 ms, about 1 % of an SSIM sample (157 ms of CPU in GuiAssert).
- The cost is the image work itself: grabbing and PNG-encoding the frame
  (about 104 ms) and decoding and comparing two frames (about 53 ms). A port
  would have to re-implement that work on three platforms and would cost the
  same unless it changed the work; changing the work (comparing at a lower
  resolution, or handing frames over without a PNG round trip) is a
  GuiAssert contract change that every consumer gets, which is the better
  place for it.
- A separate process is what contains defects like the measured memory
  retention: restarting it bounds the damage, and costs one process start
  (about 40 ms of CPU) per 20 requests. A native library would put the Nim
  runtime, and any such retention, into the Agent Harbor daemon itself, and
  would bind its build to GuiAssert's toolchain.

#### Default sampling parameters

Chosen from the Linux measurements above; to be revisited when macOS and
Windows are measured.

| Parameter                       | Default                                                                                                    | Why                                                                                                                                                                                                                                                                                                                                      |
| ------------------------------- | ---------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Accessibility snapshot interval | 1 s, stored only on change                                                                                 | The text-first pipeline (SAA-AREQ3) costs 6.2 % of a core and 0.54 MiB an hour at this rate, the cheapest record of what was on screen                                                                                                                                                                                                   |
| Accessibility full snapshot     | interval 5 min (the keyframe rule above), deltas between                                                   | 11 full snapshots and 905 deltas an hour; a reader needs one full snapshot and the deltas after it                                                                                                                                                                                                                                       |
| SSIM change threshold           | 0.1 on `1 - SSIM` of the most-changed 4x4 tile                                                             | Half of the samples above 0.05 fall between 0.05 and 0.1: small changes, whose text the accessibility pipeline records anyway; above 0.1 the count falls only 17 % more by 0.15, so a higher threshold saves little and risks missing a new line                                                                                         |
| SSIM sample interval            | 5 s, and only for windows with no usable accessible text                                                   | At 1 s the pixel pipeline costs 17.9 % of a core, nearly all of it GuiAssert's image work, which scales with the sample rate; at 5 s it costs 3.7–4.1 % (two shortened runs) and stores about 27.5 MiB an hour (likely low; see the method); a change is still recorded within 5 s                                                       |
| Pixel keyframe interval         | 5 min (the keyframe rule above), diffs of changed 32-px blocks between                                     | 12 keyframes and 619 diffs an hour; no diff chain (diffs are against the last keyframe)                                                                                                                                                                                                                                                  |
| Entry frequency ceiling         | one entry per pipeline per sample interval                                                                 | Follows from sampling; no burst can exceed it                                                                                                                                                                                                                                                                                            |
| Continuous video                | off by default; 2 fps, hardware H.264 where available, else libx264 `veryfast` CRF 30, a keyframe a minute | The cheapest complete visual record (1.3 % of a core and 9.9 MiB an hour with VAAPI; 2.0 % and 21.6 MiB with libx264), but it has no per-change entries and exclusions (SAA-AREQ5) would have to be burned into every frame before encoding; for modes that require a full visual record (organization monitoring, agent-session review) |
| GuiAssert `serve` restart       | every 20 requests                                                                                          | Bounds the daemon at about 20 × 12 MiB above its start (`ssim` peaked at 301 MiB PSS for the whole pipeline)                                                                                                                                                                                                                             |

### Capture building blocks as implemented (SDS15)

Implemented on Linux on 2026-10-27, from the Linux defaults above (SDS14 is
still `in_progress`: macOS and Windows are not measured). macOS and Windows
have native snapshot readers that have not been compiled or run yet (below).

**Where it lives.** `crates/ah-screen-activity` is the library:
`snapshot` (the focused-window snapshot and the redacted display frame),
`exclusions` (the rules, the deny-list patterns and the pause gate),
`guiassert_source` (the reader over GuiAssert), `frame` (frames decoded and
redacted in memory), `staging` (memory-backed files for GuiAssert's
path-based contract), `accessibility` (the record format, moved from the
SDS14 benchmark so the archive and the benchmark share it) and the change
detectors. `ah desktop snapshot`, `detect-changes` and `detect-windows`
([CLI/desktop.md](CLI/desktop.md#ah-desktop-snapshot)) are thin commands
over it. `crates/ah-private-desktop` holds the private headless desktop that
the benchmark and every SDS15 test run in (the isolation re-exec, the
private GuiAssert session, the fixture scene, the fake operator desktop and
its process scan).

**GuiAssert integration, per the SDS14 decision.** Every desktop read is a
GuiAssert verb through the binding: `windows`, `tree --window`, `screenshot
--window` or the display, `ocr --image`, `vision-compare`, `vision-windows`.
A one-shot `ah desktop snapshot` uses the CLI transport; a capture loop
(SDS16) uses `guiassert serve` restarted every 20 requests.

**One snapshot** (`capture_focused`) reads in this order: the pause gate;
the window list and the focused window's tree; the window verdict; the
pause gate again (a pause during the first read takes no pixel); the pixels;
a second window list and tree; the pause gate again. Focus that moved to
another window, or a window that moved, discards the snapshot. A window that
became private or deny-listed between the reads is excluded. A field that is
secure in either read is removed from the text of the first and blanked at
its bounds from both. The text is pruned by node path, and paths are role
indices, so a field that turned secure only in the second read must be at a
node of the same role and bounds in the first; otherwise (a node inserted
before it renumbered it) the snapshot is discarded as `tree-changed`, since
its plain text could survive in the first read under its old path. A pause that landed during the capture,
even one already lifted, discards it (the gate's ticket carries a generation
that every pause and resume bumps). An excluded window yields only
`{"status": "excluded", "reason": …}`: nothing about the window but the
rule's name.

**Exclusions** (`ExclusionPolicy`), applied inside the building block:

- _Secure text fields_: GuiAssert's `protected` state (its C3: AT-SPI
  `password text`, macOS `AXSecureTextField`), a native password role, or UI
  Automation `IsPassword`. The node and its subtree leave the text; its
  bounds plus 2 px are blanked. A showing secure field without bounds, or a
  truncated tree (an unread part may hold one), withholds the pixels.
- _Private and incognito windows_: a window title or accessible window name
  ending in "(Incognito)" (Chromium and Chrome put it on the accessible
  title), "(Private)" (Brave), "Private Browsing" (Firefox and its forks),
  "InPrivate" or containing "[InPrivate]" (Edge); and every window of Tor
  Browser and Mullvad Browser (always private, so their titles carry no
  marker). A page whose title merely mentions incognito mode is not a
  private window; one whose title ends in a marker is excluded (harmless).
  The markers are English only: see "Residual risks" below.
- _Capture-protected windows_: macOS `NSWindow.sharingType = none`
  (`kCGWindowSharingState`), Windows `SetWindowDisplayAffinity`. Linux has
  no such mechanism (an X server or a wlroots screencopy gives every pixel
  to any client allowed to capture), so the GuiAssert reader reports a known
  `false` there. GuiAssert's contract has no field for it, so on macOS and
  Windows the GuiAssert reader reports _unknown_, which excludes every window
  ([issue](../issues/2026-10-27-guiassert-contract-has-no-capture-protection.org));
  the native readers read it directly.
- _Deny lists_ (`[screen-activity.exclusions] deny-apps`, `deny-urls`,
  [Configuration.md](Configuration.md#screen-activity-section)): an
  application entry is compared case-insensitively with every identity the
  platform gives (application id, bundle id, name; X11 has no application
  id, so the name is `WM_CLASS`), `*` matching any run. A URL entry is
  `host`, `host:port`, `host/path-prefix` or `scheme://host[:port][/path]`,
  matched with the WHATWG parser: hosts after IDNA mapping, case-insensitive,
  covering subdomains, a leading `www.` dropped (Chromium's bar hides it);
  userinfo never taken for the host; ports with the scheme's default filled
  in; a path prefix at a segment boundary,
  case-insensitively and after percent-decoding. A browser's URL is its
  address bar, found by the bar's accessible name ("Address and search bar",
  "Search or enter address", …). A bar that shows no scheme matches any
  scheme and port a pattern names. A browser is recognised by every
  identity its platform reports (`WM_CLASS`, the AT-SPI name, a Flatpak or
  Snap id such as `com.microsoft.Edge`), because only a recognised browser
  whose bar cannot be read is excluded as an unknown state.
- _Pause_: `[screen-activity] paused`, and the `PauseGate` a capture tool
  shares with whatever pauses it.
- _Fail closed_: an unreadable or timed-out tree (an application that stops
  answering AT-SPI: excluded before any pixel is taken), a window with no
  application identity while `deny-apps` is set, a browser whose bar cannot
  be read or does not parse while `deny-urls` is set, and unknown capture
  protection are all excluded as `unknown-state`.

The three keys are security-critical (`policy_floor`, `BoolSafe(true)` and
`GrowIsTightening`) and folded with SDS7's `narrow_layer`: repository and
workspace layers may only pause and add. The always-on exclusions have no
key. A configuration that does not load or a malformed entry refuses the
capture.

**Pixels never touch disk unredacted.** GuiAssert writes a capture to the
path it is given, so that path is in a private (0700) directory on tmpfs or
ramfs (`$XDG_RUNTIME_DIR`, else `/dev/shm`; `statfs(2)` checked), read into
memory and unlinked when the verb returns; every GuiAssert child gets
`TMPDIR` there too, so Tesseract's scratch stays in memory. Without such a
directory a snapshot is text-only. Redaction is in memory: secure fields,
and every window in front of the captured one (a window capture without a
compositor is a crop of the screen). Only redacted frames (`RedactedFrame`,
which only the snapshot module can make) are encoded, compared or read by
OCR. In the display frame for pixel-only work (`capture_display`), every
on-screen window is judged: an excluded one, or one whose tree is unreadable
or truncated, is blanked whole. That over-redacts an allowed window lying
over an excluded one; the alternative, subtracting the windows in front,
would trust that they are opaque.

**Text first.** The tree's text in reading order is the snapshot's text when
it carries at least one letter or digit beyond the window title; only then is
OCR skipped. Otherwise OCR reads the redacted frame and the snapshot says
`textSource: "ocr"`.

**Change detection and window detection** over redacted frames:
`RedactedChangeDetector` (the SDS14 `ChangeDetector` rule, 4x4 tiles,
threshold 0.1, against the last keyframe) and `detect_windows_redacted`;
`ah desktop detect-changes` and `detect-windows` expose them, and the file
forms (`ChangeDetector`, `detect_windows`) for recordings the caller holds.

**Native readers, pending.** `ah desktop snapshot --substrate native` has an
AX reader on macOS and a UI Automation reader on Windows, behind the
`native-desktop-snapshot` feature of `ah-cli`, off by default: the host they
were written on has no macOS or Windows toolchain, so neither has been
compiled. Neither takes pixels yet, so neither has an OCR fallback. Until
they are verified, macOS and Windows snapshots need `--substrate guiassert`.

**Residual risks** (SDS15 review, 2026-10-27), each recorded where it is not
fixed here:

- _Private windows are recognised by English title markers only_. A
  browser in another language, a browser in permanent private mode other
  than Tor and Mullvad Browser (Firefox with
  `browser.privatebrowsing.autostart` titles its windows like normal ones),
  Safari, or a browser the list does not know, is captured as a normal
  window. The title is the window manager's and the accessible name, not
  the drawn title bar, so a narrow window does not lose its marker; the
  markers were not checked against real browsers
  ([issue](../issues/2026-10-27-private-browser-windows-are-recognised-only-by-english-title-markers.org)).
- _GuiAssert writes its helpers' output to its state directory_. On Linux
  every capture helper's standard output goes to a file under
  `<state-dir>/<backend>/run-*/` while it runs; for `x11_probe list` that is
  every window's title, excluded windows included. Agent Harbor's default
  state directory is under `$TMPDIR`, which may be on disk. No pixel is
  written there (an `strace` of the exclusion tests shows the raw frames
  only in the staging directory), and pointing `AH_GUIASSERT_STATE_DIR` at a
  tmpfs directory keeps the titles in memory too
  ([issue](../issues/2026-10-27-guiassert-writes-tool-output-under-the-state-directory.org)).
- _An existing `guiassert serve` daemon_ (`AH_GUIASSERT_SOCKET`) was started
  with its own `TMPDIR`, so its OCR scratch (of frames that are already
  redacted) is wherever that is. The raw capture still goes to the staging
  path Agent Harbor names.
- _A crash between the capture and its read_ leaves that raw frame in the
  staging directory (memory-backed, mode 0700) until the directory is
  cleaned up: at logout for `$XDG_RUNTIME_DIR`, at reboot for `/dev/shm`.
- _Pixel-only window detection over the redacted display_ (`detect-windows`
  without an image) may report a blanked rectangle as a window: an excluded
  window's position and size, never its content.
- _A capture whose scale is not a positive number_ cannot be redacted, so
  its pixels are withheld (and a display frame is an error) rather than
  blanked at the wrong place.

**Tests.** `crates/ah-screen-activity/tests/capture_building_blocks.rs` and
`crates/ah-cli/tests/desktop_snapshot_cli.rs` run real GTK 4 fixture windows
in private GuiAssert sessions, each in an isolated re-execution under a fake
operator desktop whose processes are scanned, as the SDS14 smoke test does.
The races (focus moving, a field turning secure, a pause, a window moving)
are unit tests over a scripted reader in `snapshot/tests.rs`.

### Trust modes

| Mode            | Who enables it            | Who holds the read key                       | Visible to the person at the screen         |
| --------------- | ------------------------- | -------------------------------------------- | ------------------------------------------- |
| `personal`      | The user                  | The user (their vault)                       | Their own setting; indicator optional       |
| `agent-session` | The user or the launch    | The user who launched the agent              | Shown in the session's task view            |
| `org-monitored` | The organization's policy | The organization (org key), never the vendor | Mandatory, persistent indicator (SAA-AREQ2) |

Each mode is a separate archive with its own key. An organization archive is
encrypted to an organization key that the organization's administrators hold.
Its policy (what is captured, retention, who may search) is part of the
organization's configuration and is shown to the monitored user. A user's
personal archive on the same machine is not readable by the organization, and
the organization's archive is not readable by the user. Legal requirements for
monitoring (notice, consent, works councils, data-protection law) differ by
jurisdiction. The product makes monitoring visible and policy-bound; whether
it is lawful in a given place is the deploying organization's responsibility,
and the setup flow says so.

### Layer 3: storage

The archive reuses the write-only path planned for history and recordings in
[Encrypted-Chat-History-Database.md § Lockable history key](Encrypted-Chat-History-Database.md#lockable-history-key):

- Each archive has an X25519 key pair. The **public key** is given to the
  capture tool. The **private key** is held as described in
  [Sensitive-Store-Key-Custody.md](Sensitive-Store-Key-Custody.md).
- The capture tool groups entries into **chunks** (a few minutes of activity).
  Each chunk gets a fresh data key, is compressed (zstd for text, a video or
  image codec for keyframes), sealed with the data key (XChaCha20-Poly1305 with
  the vault's key commitment), and the data key is sealed to the archive
  public key (ephemeral X25519, HKDF, AEAD, as `ah-vault-crypto::wrap`).
- Chunks are append-only files with a small plaintext header: format version,
  archive id, time range, chunk sequence number and a hash of the previous
  chunk, so deletion or reordering is detectable. Nothing else is in
  plaintext.
- An **index** (time, application, window, text) is built only where the
  private key is: the daemon ingests sealed chunks after unlock into a
  page-encrypted SQLite database with FTS5, as `history.sqlite` does
  (SDS3). Until then the chunks sit sealed in a spool, exactly like history
  written while locked.
- **Retention** deletes whole chunks by age and size. A sweep first commits,
  in one index transaction, the deletion of the expired chunks' index rows
  and the new front of the retained chain (the first retained sequence
  number and the previous-chunk hash its header names); only then does it
  remove the chunk files. Verification starts from that recorded front, so
  retention never reads as deletion, and a sweep interrupted after its
  transaction removes the remaining expired files on its next run. The index
  overwrites deleted pages (`secure_delete`) and the sweep checkpoints its
  WAL, so expired text leaves no pages on disk (SAA-AREQ8). Organization
  archives take their limits from organization policy.

Residual leakage, accepted: chunk sizes and times reveal how much activity
there was and when, not what it was.

### Layer 4: search

- Full-text search over captured text with FTS5 (words and substrings),
  filtered by time range, application, window title, URL and, for agent
  archives, session.
- An entry's source label is stored with its index rows and embeddings. A
  search admits a labelled entry only for a principal that could read its
  source, in the query itself, before any match is scored or a snippet is
  cut, so an entry the principal may not read is neither returned nor
  counted. A returned labelled entry is charged to its source's budget and
  masked as that source is (SAA-AREQ9).
- Optional semantic search through [Semantic-Index.md](Semantic-Index.md),
  computed where the key is. Embeddings are as sensitive as the text, so
  they are stored inside the encrypted index, never alongside the sealed
  chunks.
- Results are entries: time, application, window, matching text snippet and
  a thumbnail of the nearest keyframe. Opening an entry reconstructs the
  frame from its keyframe and diffs.
- Agents use the delivery surfaces of
  [Sensitive-Data-Sources.md § Delivery to agents](Sensitive-Data-Sources.md#delivery-to-agents):
  `ah history search --source screen-activity` and the MCP tools, with grants,
  budgets, masking and audit. Images are returned only when the grant allows
  them, since an image cannot be masked as reliably as text.

### Importing existing archives

| Tool       | Format                                                                                                                                                                                                                                                                                                                                                                     | Plan                                                                                                                                                     |
| ---------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| screenpipe | Open source (MIT). SQLite (`~/.screenpipe/db.sqlite`) with frames, OCR text, transcripts and FTS; MP4 media under `~/.screenpipe/data/` ([docs](https://docs.screenpi.pe/architecture))                                                                                                                                                                                    | Optional importer. The schema should be read from the source at a pinned version, since published descriptions differ.                                   |
| Recall     | Originally an unencrypted SQLite database (`ukg.db`) plus JPEG snapshots. Since the 2024 redesign, data is encrypted inside a VBS enclave with keys bound to Windows Hello ESS, and only the enclave releases it after authorization ([Microsoft, 2024-09-27](https://blogs.windows.com/windowsexperience/2024/09/27/update-on-recall-security-and-privacy-architecture/)) | No supported import path. Out of scope.                                                                                                                  |
| Rewind     | Undocumented. Screen and audio capture was turned off on 2025-12-19 after the Meta acquisition of Limitless ([9to5Mac](https://9to5mac.com/2025/12/05/rewind-limitless-meta-acquisition/))                                                                                                                                                                                 | Out of scope. An existing local store may still be readable on an unwiped Mac, but the format is unverified and undocumented, so no importer is planned. |

Using either commercial tool directly as Agent Harbor's archive is not viable:
Recall's data is reachable only through the enclave and its own UI, and
Rewind's capture no longer runs.

## Open Questions

- **GuiAssert integration.** Decided: a subprocess over GuiAssert's contract,
  with `guiassert serve` for latency and a Nix-pinned binary for packaging
  ([Computer-Use/GuiAssert-Substrate.md](Computer-Use/GuiAssert-Substrate.md)),
  confirmed by the SDS14 measurements against a Rust port and a native
  library ([Decision: GuiAssert integration](#decision-guiassert-integration)).
  Open: GuiAssert's `serve` keeps memory per request, so capture loops
  restart it every 20 requests until that is fixed in GuiAssert.
- **Capture cost.** Measured on Linux (SDS14,
  [Capture cost](#capture-cost-sds14)) and the defaults chosen from it. Open:
  the macOS and Windows measurements, and battery drain, which needs a
  laptop; the defaults are revisited when they exist.
- **Pixel record: keyframes or video.** On Linux, continuous hardware-encoded
  video at 2 fps costs less than a tenth of the CPU of SSIM-gated keyframes at one
  sample a second, and stores less. It is not the default because it has no
  per-change entries and exclusions would have to be burned into frames
  before encoding. Whether full-record modes (organization monitoring,
  agent-session review) should use it is for SDS16 and SDS18 to decide.
- **Images and masking.** Text is masked before it leaves the daemon
  (SDS-AREQ7). Images can carry the same secrets. Options: return images only
  under a step-up grant, or redact OCR-detected secrets in the image.
- **Organization archives and personal data.** Should an organization archive
  exclude the user's personal trust-mode windows (a personal browser profile),
  and who decides?
- **Agent-session archive by default.** Should agent desktop sessions be
  archived by default (they are not the user's own screen), with the archive
  encrypted to the launching user?
- **Audio.** Rewind and screenpipe also record audio. Out of scope here
  unless the developer wants it.

## Key Integration Tests

- A capture of a scripted desktop session in an agent desktop produces entries
  whose text comes from the accessibility tree for an accessible app, and from
  OCR only for an inaccessible one.
- A password typed into a secure field, a private browser window and a
  deny-listed app appear in no chunk, as text or pixels (scan of decrypted
  chunks, with a negative control that captures the same screen without
  exclusions).
- The capture process, given only the public key, cannot decrypt a chunk it
  wrote (falsifying mutation: giving it the private key makes the test fail).
- Deleting or reordering a chunk is detected on ingest.
- Retention removes chunks and index rows past the limit.
- A capture of the GUI and of the WebUI showing a fixture transcript contains
  none of it by default; with the opt-in, a session granted only
  `screen-activity` cannot retrieve the transcript text (SAA-AREQ9).
- Organization mode: the indicator is present on every display while capture
  runs, and capture stops when the indicator process is killed.
