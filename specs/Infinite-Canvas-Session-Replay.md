---
title: Infinite-Canvas Multi-Session Replay
status: Draft
last_updated: 2026-12-15
---

# Infinite-Canvas Multi-Session Replay

> **Status:** ☐ Proposed (implementation-ready specification, 2026-12-15).
> **Milestones:** [`milestones/Infinite-Canvas-Session-Replay.milestones.org`](../milestones/Infinite-Canvas-Session-Replay.milestones.org).
> **Related specs:** [`ah-agent-record.md`](ah-agent-record.md), [`AHR-Event-Fusion.md`](AHR-Event-Fusion.md), [`Session-Events.md`](Session-Events.md), [`Encrypted-Chat-History-Database.md`](Encrypted-Chat-History-Database.md), [`WebUI-PRD.md`](WebUI-PRD.md), [`WebUI-Task-Details-Page.md`](WebUI-Task-Details-Page.md), [`WebUI-Terminal-Size.md`](WebUI-Terminal-Size.md), [`Agent-Anti-Halting.md`](Agent-Anti-Halting.md), [`Fleet-Session-Archive.md`](Fleet-Session-Archive.md).

---

## 1. Purpose & Primary Use Cases

Agent Harbor orchestrates autonomous multi-agent builds spanning dozens to hundreds of concurrent coding sessions across multiple fleet hosts, milestones, and manager/coordinator/worker/reviewer hierarchies. Every recorded session already captures a byte-perfect PTY stream (`recording.ahr`) and structured lifecycle telemetry (`events.ahr`), but existing viewers (`ah agent replay`, `SessionViewer`, and the WebUI's `@xterm/xterm` `TerminalPanel.tsx`) are single-session tools that cannot present a fleet-scale autonomous run as one synchronized visual artifact.

This specification defines Agent Harbor's **Combined Infinite-Canvas Multi-Session Replay Tool**, serving three primary use cases from a single shared data format and rendering engine:

1. **Flagship Launch Video Production (GRIP Single-Prompt Autonomous Build):** Render deterministic, jitter-free **4K 60 fps** videos of real 40–250+ session autonomous fleet builds — opening at constellation altitude as dozens of terminals pop into existence, accelerating through parallel compilation surges at `100×–300×`, smoothly easing down to `1×` as the camera glides into a single terminal during an Anti-Halting deadlock recovery or F\*/Pulse verification turning green, and pulling back out as milestones land.
2. **Live Interactive Show HN & Public Web Replay Embed:** Ship a zero-backend static web bundle playable directly from `docs.agent-harbor.com` or a Show HN launch page over plain static object storage / CDN (using HTTP `Range` or chunked static fetches). Any viewer can pause at any second, pan across 200+ real terminals, zoom into a single glyph, scrub across hours of autonomous execution in `< 16 ms`, copy real terminal output, and verify provenance down to the exact session ID, git commit SHA, and raw `.ahr` recording.
3. **Post-Mortem & Fleet Observability Replay (WebUI + CLI):** Provide an interactive multi-session replay route inside Agent Harbor WebUI (`/replay/canvas`) and a standalone CLI (`ah replay canvas`) so operators and teams can inspect fleet failures, Anti-Halting interventions, Inbox bottlenecks, and cross-host concurrency patterns after a campaign finishes.

### Why a Purpose-Built Multi-LOD Canvas Engine Is Required

Agent Harbor's existing single-session WebUI terminal (`webui/app/src/components/task-details/TerminalPanel.tsx`) mounts `@xterm/xterm` (`5.5.0`) and seeks via `GET /api/v1/sessions/{id}/recording/keyframes` (`crates/ah-recorder/src/keyframes.rs`), which returns ANSI escape strings repainted into a live DOM/Canvas xterm instance. Mounting `200+` simultaneous `@xterm/xterm` instances in a browser fails on three axes:

- **Heap & DOM explosion:** Each xterm instance allocates scrollback buffers, DOM layers, and JS VT parsers (`~4–12 MB` each, `> 1.5 GB` for 250 sessions).
- **Scrubbing latency:** Re-parsing ANSI repaint strings + delta bytes across 200 live JS VT emulators on every scrub tick blows past the `16.67 ms` 60 fps budget by an order of magnitude.
- **Scale legibility:** At `0.05×` fleet altitude, rendering individual glyphs is wasted GPU work and produces aliasing noise rather than readable fleet activity.

Instead, this tool **reuses** `ah-recorder`'s existing `AHRC`/`AHRE` block reader, `vt100::Parser` fork, and `SessionEvent` schemas during an offline/background **Rust indexing pass** (`crates/ah-canvas-replay`) to produce compact binary cell-grid keyframes, sparse row deltas, pre-downsampled syntax rasters, and byte-throughput histograms. The browser engine (`@agent-harbor/canvas-replay`) renders `200+` simultaneous panes at `60 fps` using a single **WebGL2 instanced multi-LOD pipeline** (with a Canvas2D fallback), keeping `@xterm/xterm` strictly out of the canvas hot path.

---

## 2. Requirements

### ICSR-REQ1: Multi-session replay manifest and `.ahrc` bundle format

A multi-session replay is defined by a versioned `replay-manifest.json` (schema version `1`) and its referenced binary session frame chunks, packaged either as an unpacked static directory (for CDN / static web hosting) or as a single portable `.ahrc` ("Agent Harbor Replay Canvas") container file carrying magic `b"AHCR"` v1 (distinct from the per-block `AHRC` `0x43524841` magic inside individual `.ahr` recordings) with an appended range-addressable Table of Contents (TOC).

Every session entry in `replay-manifest.json` MUST record:

- `session_id`: globally unique session identifier.
- `source_ahr`: relative path, URI, or chunk reference to the source recording (`recording.ahr` + optional `events.ahr`, or combined `{session_id}.ahr`, including `AHRE` v1 sealed archives when unlocked at build time).
- `frame_chunks[]`: ordered list of indexed binary frame chunk descriptors (`chunk_id`, `path` or byte `offset`/`length` in `.ahrc`, `start_ms`, `end_ms`, `sha256`).
- `started_at_ms` and `ended_at_ms`: wall-clock Unix epoch milliseconds synchronized across all participating fleet hosts via deterministic clock-skew normalization (preserving raw unadjusted timestamps in `raw_started_at_ms` / `raw_ended_at_ms` and per-host `clock_skew_ms` for auditability).
- `host`, `agent`, `role` (one of `manager`, `coord`, `impl`, `review`, `supervisor`), `milestone`, `parent_session_id` (nullable), `repo`, `initial_cols`, `initial_rows`.
- `commits[]`: attributed git commits (`sha`, `short_sha`, `branch`, `message_summary`, `ts_ms`) extracted from `SessionGitCommitAttributed` events or explicit manifest enrichment.
- `events[]`: time-ordered semantic markers extracted from `RecAgentEvent` / `RecSnapshot` / `RecMark` records (`inbox_decision`, `anti_halting_recovery`, `overload_hold`, `test_pass`, `test_fail`, `commit`, `snapshot`, `error`, `milestone_done`), each with `ts_ms`, `kind`, `label`, `severity`, and optional `anchor_byte`.

_Observed by:_ unit and integration tests in `crates/ah-canvas-replay` verifying directory and `.ahrc` bundle round-trips, clock-skew normalization across multi-host fixtures, split `recording.ahr`+`events.ahr` vs combined `.ahr` ingestion, and `AHRE` unsealing.

### ICSR-REQ2: Pre-indexed headless VT cell-grid keyframes and deltas for `< 16 ms` O(1) scrubbing

A Rust indexer (`crates/ah-canvas-replay`, built on `ah-recorder`'s `AhrReader` and workspace `vt100` parser) MUST decode every session's `RecData` and `RecResize` stream once through a headless VT100/ANSI emulator to emit compact binary frame chunks (`AHCF` v1) containing:

1. **Seekable screen-state keyframes:** full cell grid (`cols × rows` Unicode codepoints + packed 24-bit/indexed foreground & background colors + SGR attribute flags: bold, dim, italic, underline, reverse, wide-char continuation), cursor `(col, row, visible, style)`, and alternate-screen flag. A keyframe is emitted at session start, on every `RecResize`, and whenever `keyframe_interval_ms` (default `2000 ms`) or `keyframe_interval_bytes` (default `65536` PTY bytes) elapses since the previous keyframe.
2. **Sparse delta frames:** row-level / cell-run diffs between consecutive visible terminal states coalesced to a configurable minimum frame quantum (default `16 ms`, matching 60 Hz), preserving exact screen state at every timestamp while collapsing intermediate burst writes.
3. **Pre-computed Medium-LOD rasters and Far-LOD throughput series:** compact per-keyframe/delta line-density color strips (for Medium LOD) and 250 ms bucketed raw PTY byte-rate samples (for Far LOD heat pulses).

Seeking to **any** global timestamp `t_replay_ms` across `200+` concurrent sessions MUST complete in `< 16 ms` at the 95th percentile on an already-fetched chunk window via `O(log K)` binary search on each active session's keyframe offset table followed by applying at most one keyframe interval of sparse deltas.

_Observed by:_ unit tests proving bit-exact cell-grid equivalence between indexed seek at arbitrary timestamps and fresh `vt100::Parser` replay from byte 0, plus a 200-session random-scrub benchmark asserting p95 seek latency `< 16 ms`.

### ICSR-REQ3: Deterministic redaction, dead-air compression, and curation without falsifying bytes

Before writing public or shareable replay bundles, the indexer MUST support a deterministic, reproducible curation pass controlled by a `curation.toml` / CLI flags:

- **Deterministic secret & identifier redaction:** Runs `ah-credentials` secret detectors plus configurable regex/literal rules (API keys, bearer tokens, private IPs, hostnames, absolute home paths) over decoded PTY cells and `events[]` metadata, replacing matched character spans with fixed-width visual redaction blocks (`█` / `[REDACTED:<tag>]`) so column alignment and terminal layout are preserved without mutating source `.ahr` files. Every bundle records `redaction.applied`, `redaction.rules_sha256`, and per-category match counts in `replay-manifest.json`.
- **Dead-air compression markers:** Detects fleet-wide quiet intervals (configurable threshold, e.g., `< 64 B/s` aggregate PTY throughput across all active sessions for `>= 10 s`) and emits advisory `dead_air_spans[]` (`start_ms`, `end_ms`, `suggested_speed`) in the manifest. Original wall-clock timestamps and terminal bytes are **never** deleted or fabricated; compression is applied non-destructively by the playback clock when "Skip dead air" is enabled or referenced by choreography scripts.
- **Highlight bookmarks:** Emits curated or auto-extracted `bookmarks[]` (`id`, `ts_ms`, `session_id`, `title`, `category`) so viewers and choreography authors can jump directly to pivotal moments.

_Observed by:_ unit tests verifying identical SHA-256 bundle outputs across repeated runs on the same inputs + curation rules, zero secret leakage for all `ah-credentials` canary patterns, and preserved byte/timestamp fidelity when dead-air compression is toggled off.

### ICSR-REQ4: Infinite zoomable 2D canvas sustaining `60 fps` with `200+` simultaneous panes

The interactive canvas engine (`@agent-harbor/canvas-replay`) MUST provide a smooth 2D world-space pan and continuous zoom camera spanning `0.05×` (full fleet constellation altitude) to `4.0×` (single-terminal close-up inspection), with zoom-to-pointer anchoring, damped inertia, and viewport frustum culling backed by a spatial index.

With `200+` simultaneously active, streaming terminal panes visible in the viewport at 1080p or 4K, the WebGL2 renderer MUST sustain `>= 60 fps` (p95 frame render + state update time `<= 16.67 ms`) with zero per-frame DOM mutations for terminal cells. A Canvas2D fallback renderer MUST render the same scene graph when WebGL2 is unavailable (degrading smoothly without crashing).

_Observed by:_ headless Chromium performance benchmark (`bench_canvas_200_panes_60fps`) measuring p95 frame time over a 10-second pan/zoom + active streaming pass across 200+ synthetic sessions.

### ICSR-REQ5: Three-tier Level of Detail (LOD) terminal renderer with hysteresis

Each visible terminal pane MUST dynamically select its rendering tier from its projected screen width `w_px = pane_world_width * camera_zoom * device_pixel_ratio` (with an `8%` hysteresis deadband around tier boundaries to prevent zoom flicker):

- **Close LOD (`w_px >= 240 px`, logical CSS px `>= 240` at 1× DPR):** Full crisp monospace glyph grid drawn via GPU-instanced quads sampling a pre-rasterized font atlas (`JetBrains Mono`, `Geist Mono`, or `SpaceMono`, with dynamic fallback glyph rasterization for Unicode box-drawing/symbols), full 24-bit TrueColor + 256-color + ANSI 16 palette, SGR attributes (bold, dim, italic, underline, inverse), active cursor, and pane header chrome (`session · host · role · milestone · status badge`).
- **Medium LOD (`60 px <= w_px < 240 px`):** Downsampled mini-terminal line-bar syntax raster texture generated from the real cell grid (preserving per-row indentation, line length, and dominant ANSI colors), subtle live PTY activity pulse, compact header bar, and bold semantic status rim:
  - `running`: cobalt (`#3B82F6`)
  - `awaiting_input` / Inbox decision: amber (`#F59E0B`)
  - `anti_halting` recovery: crimson (`#EF4444`) transitioning smoothly to emerald (`#10B981`) on recovery confirmation
  - `error`: rose (`#F43F5E`)
  - `completed`: muted slate (`#64748B`)
- **Far LOD (`w_px < 60 px`):** Dense constellation heat-tile whose luminance and pulse cadence are driven directly by the session's real PTY byte-throughput series (`bytes/s`), surrounded by translucent milestone cluster halos and cluster-level labels.

_Observed by:_ Playwright visual-regression golden snapshot tests capturing identical synthetic multi-session scenes at Close (`zoom = 1.5`), Medium (`zoom = 0.25`), and Far (`zoom = 0.06`) LODs, plus unit tests verifying hysteresis band transitions and status-rim color state mapping.

### ICSR-REQ6: Dynamic session pop-in/fade-out lifecycle and deterministic spatial layouts

The layout engine MUST provide four deterministic, non-overlapping 2D spatial layout algorithms selectable at runtime or via choreography:

1. **Milestone Cluster (`milestone_cluster`):** Groups sessions by `milestone` into bounded non-overlapping cluster islands with cluster halos and milestone headers, packing panes within each island by start time.
2. **Host Grid (`host_grid`):** Partitions the canvas into horizontal or tiled host lanes (`host`), placing concurrent sessions on each machine into non-overlapping columns/rows.
3. **Hierarchy Tree (`hierarchy_tree`):** Lays out sessions by `parent_session_id` lineage (Manager → Coordinator → Implementer / Reviewer / Supervisor) with anti-overlap subtree packing and Bézier spawn edges connecting parent panes to active children.
4. **Timeline Spiral / Packing (`timeline_spiral`):** Places sessions outward from the canvas origin in chronological `started_at_ms` order using deterministic guillotine/spiral non-overlapping box packing.

Session visibility follows real lifecycle timestamps:

- **Pop-in:** When `t_replay_ms >= started_at_ms`, the pane smoothly enters with a `250 ms` (presentation-time) spring curve (`scale: 0.85 → 1.0`, `opacity: 0.0 → 1.0`).
- **Active:** Streams real PTY frames across `[started_at_ms, ended_at_ms]`.
- **Collapse / Fade-out:** After `ended_at_ms + linger_ms` (default `3000 ms` presentation time or configurable replay-time linger), the pane gracefully collapses/fades out (`opacity: 1.0 → 0.0`, `scale: 1.0 → 0.90` over `300 ms`) to reclaim visual focus — or transitions to a subtle low-opacity completion tombstone / archive trail when `ended_mode = "tombstone"`.

All layout coordinates MUST be pure functions of `(manifest, layout_mode, layout_options)` with zero non-deterministic randomness, ensuring identical pane geometry across interactive playback and offline 4K60 renders.

_Observed by:_ unit tests verifying zero bounding-box overlap across all 4 layouts on a 250-session fixture, determinism across repeated invocations, and exact lifecycle alpha/scale curves at boundary timestamps.

### ICSR-REQ7: Unified global timeline clock, variable time-warp, and keyboard/pointer controls

A single authoritative timeline controller drives all sessions on the global replay clock `t_replay_ms ∈ [manifest.start_ms, manifest.end_ms]`:

- **Live playback speed control:** Preset steps (`0.25×`, `1×`, `5×`, `25×`, `100×`, `300×`) plus continuous logarithmic slider (`0.1×` to `500×`) and optional dead-air auto-acceleration toggle.
- **Interactive timeline scrubber:** Displays an aggregate fleet-concurrency sparkline, milestone phase bands, and clickable event pins (Inbox decisions, Anti-Halting recoveries, commits, errors). Dragging the scrubber seeks all active panes live in `< 16 ms`.
- **Keyboard & pointer controls:**
  - `Space`: play / pause
  - `[` / `]`: step playback speed down / up through presets
  - `,` / `.`: step backward / forward by one frame quantum (or next/previous event with `Shift`) when paused
  - `f`: smoothly fit camera to all currently active panes
  - `0`: reset camera to full fleet overview
  - `1`–`4`: switch spatial layout mode
  - **Click pane:** lock & smoothly follow camera onto that pane (and optionally open Provenance Inspector)
  - `Esc`: release camera lock and close inspector drawer
  - Scroll / pinch: zoom toward pointer; drag: pan with momentum.

_Observed by:_ Vitest unit tests on the timeline clock and keymap dispatcher, plus Playwright E2E tests driving keyboard shortcuts, scrubbing, and click-to-follow lock/release.

### ICSR-REQ8: Declarative camera and time-warp choreography DSL

The replay engine MUST execute declarative choreography files (`choreography.json` or `choreography.yaml`, schema version `1`) that map presentation time `video_t_s` monotonically to replay world time `t_replay_ms` and camera/UI state:

- **Time-warp speed curves:** Keyframed speed segments with easing (`linear`, `ease_in_out_cubic`, `ease_in_out_expo`, `smoothstep`) — e.g., ramping `150×` during a parallel build surge, smoothly easing down to `1×` as the camera focuses an Anti-Halting recovery or test suite turning green, then easing back out to `200×`. Replay time is computed as the exact analytical integral of the speed curve so scrubbing or frame-stepping `video_t_s` produces identical `t_replay_ms` with zero cumulative floating-point drift.
- **Camera keyframes & semantic targets:** Each camera keyframe targets either an explicit world pose `{ x, y, zoom }` or a semantic target `{ focus_session: "<id>", padding }`, `{ fit_milestone: "<name>" }`, `{ fit_active: true }`, or `{ fit_all: true }`, interpolated with smooth eased pan-and-zoom flight curves (van Wijk & Nuij logarithmic zoom-pan path).
- **Overlays & captions:** Optional lower-third milestone caption markers (`start_s`, `end_s`, `title`, `subtitle`, `badge`), live fleet HUD counters (active sessions, lines/sec, commits landed, Anti-Halting saves, elapsed autonomous time), and spotlight dimming of non-focused panes.

_Observed by:_ unit tests verifying strict monotonicity of `video_t_s -> t_replay_ms`, analytical integral accuracy, invalid choreography rejection with line/field diagnostics, and identical `FrameDirectives` evaluation in random vs sequential order.

### ICSR-REQ9: Verifiable provenance inspector drawer

Clicking any terminal pane (or pressing `i` while locked onto a pane) MUST open a non-destructive **Provenance Inspector** side drawer displaying:

- Exact `session_id`, `host`, `agent`, `role`, `milestone`, `parent_session_id` (clickable jump to parent and child sessions), and `repo`.
- Exact lifecycle window (`started_at_ms`, `ended_at_ms`, duration, and applied `clock_skew_ms` disclosure).
- Correlated `commits[]` (full SHA, short SHA, message, timestamp, optional repo commit URL) and `events[]` (click any event to seek directly to `event.ts_ms`).
- **Exact terminal text copy:** Extracts and copies the plain-text viewport rows at `t_replay_ms` directly from the decoded cell grid (verifiable byte-for-byte against the source `.ahr` replay at that timestamp).
- **Source `.ahr` provenance:** Displays the bundle's `source_ahr_sha256` and redaction status, with an action to download the raw `.ahr` archive (when hosted/permitted) or open the live Agent Harbor Task Details page (`/tasks/{session_id}`) when embedded in WebUI.

_Observed by:_ Vitest component tests and Playwright E2E test verifying click-to-inspect populates exact metadata, event jump seeks the clock, and "Copy terminal text" matches the indexed screen buffer.

### ICSR-REQ10: Zero-backend static web embed and Agent Harbor WebUI integration

The replay UI (`@agent-harbor/canvas-replay`) MUST ship as a dual-target frontend library:

1. **Zero-backend static web bundle & embeddable widget:** Builds into a self-contained static site + embeddable JS/CSS module (`<ah-canvas-replay manifest-url="..." choreography-url="...">`) that runs from any static HTTP host or CDN (e.g., `docs.agent-harbor.com`, GRIP Show HN page) with zero server-side runtime. Fetches `replay-manifest.json` first, then streams only the binary frame chunks intersecting the current playback window (either individual chunk files or HTTP `Range` requests into a single `.ahrc` bundle), achieving first meaningful paint in `< 1.5 s` on a 250-session bundle while capping client RAM via an LRU chunk cache (default `256 MB`). Supports URL-hash deep links (`#t=142500&session=sess_42&layout=milestone_cluster&zoom=1.2`).
2. **Agent Harbor WebUI integration:** Mounted at `/replay/canvas` inside `webui/app/src/routes/(app)/replay/canvas.tsx` (SSR-safe dynamic client mount matching `TerminalPanel.tsx`), consuming daemon-served replay bundles via `GET /api/v1/replay/canvas/{bundle_id}/manifest` and `GET /api/v1/replay/canvas/{bundle_id}/chunks/{chunk_id}` (or on-demand campaign bundle generation from local `{recordings_dir}`).

_Observed by:_ static-build smoke test serving a built bundle over a plain static file server with zero API backend (verifying HTTP `Range` / chunk lazy loading and deep-link hydration), plus a WebUI route integration test in `webui/app`.

### ICSR-REQ11: Deterministic offline 4K60 video exporter and `ah replay canvas` CLI

Agent Harbor CLI MUST expose `ah replay canvas` with subcommands:

- `ah replay canvas build` — ingests one or more session directories, `.ahr` files, or a campaign/fleet export directory, runs clock-skew normalization, headless VT indexing, optional curation/redaction, and writes a static directory or `.ahrc` bundle.
- `ah replay canvas serve` — starts a zero-config local HTTP static server (with `Accept-Ranges: bytes` support) and opens the interactive canvas viewer in a browser.
- `ah replay canvas validate` — validates `replay-manifest.json`, chunk SHA-256 checksums, and an optional `choreography.json`/`.yaml` file.
- `ah replay canvas export` — deterministic offline video renderer (`--export-4k60` shorthand for `--width 3840 --height 2160 --fps 60`, `--choreography <path>`, `--out <path>`, `--codec h264|hevc|prores|raw`, `--crf 14`, `--verify-determinism`).

In export mode, the exporter launches headless Chromium (Playwright / CDP) pointing at the local static viewer in `?exportMode=1` with `requestAnimationFrame` wall-clock timing disabled. For each frame `i ∈ [0, total_frames)`:

1. Computes `video_t_s = i / fps` (exact rational step `1/60 s` at 60 fps).
2. Invokes `await window.__AH_REPLAY_STEP__(i, video_t_s)`, which synchronously awaits all required binary chunks, advances all active session grids, evaluates choreography camera/captions/springs at exact `video_t_s`, renders one complete WebGL2 frame, and calls `gl.finish()`.
3. Captures the full-resolution uncompressed framebuffer (`RGBA` / lossless PNG) and streams it directly over a pipe to `ffmpeg` (zero intermediate disk bloat for long 4K60 videos).

Because every animation, spring, cursor phase, and time-warp step is purely a function of `i / fps`, export guarantees **zero dropped frames, zero jitter, and bit-identical output frames across repeated runs** on the same renderer configuration.

_Observed by:_ CLI integration tests (`ah replay canvas build/validate/export`) rendering a short deterministic choreography twice and asserting 100% identical per-frame SHA-256 hashes and exact output frame count (`ffprobe` verification).

---

## 3. System Architecture

```text
┌──────────────────────────────────────────────────────────────────────────────┐
│                        Source Fleet Recordings (.ahr)                        │
│  host-a/{sess}/recording.ahr + events.ahr   ...   host-n/{sess}.ahr (AHRE)  │
└─────────────────────────────────────┬────────────────────────────────────────┘
                                      │
                                      ▼
┌──────────────────────────────────────────────────────────────────────────────┐
│                 Rust Indexer (`crates/ah-canvas-replay`)                     │
│  1. Unseal AHRE (if key provided) & read AHRC blocks via `ah-recorder`       │
│  2. Clock-skew normalization + parent/commit/event fusion                    │
│  3. Headless VT100 emulation (`vt100::Parser`) → cell-grid keyframes+deltas  │
│  4. Medium-LOD line rasters + Far-LOD 250ms PTY byte-rate histograms         │
│  5. Deterministic redaction (`ah-credentials`) + dead-air & bookmark pass    │
│  6. Emit `replay-manifest.json` + zstd/brotli `AHCF` chunks (or `.ahrc`)     │
└─────────────────────────────────────┬────────────────────────────────────────┘
                                      │
                  ┌───────────────────┴───────────────────┐
                  ▼                                       ▼
   ┌────────────────────────────┐         ┌───────────────────────────────┐
   │ Static Directory / CDN     │         │ Single-File `.ahrc` Archive   │
   │ replay-manifest.json       │         │ magic:"AHCR" + chunks + TOC   │
   │ chunks/s001_c000.ahcf ...  │         │ (HTTP Range addressable)      │
   └──────────────┬─────────────┘         └───────────────┬───────────────┘
                  └───────────────────┬───────────────────┘
                                      ▼
┌──────────────────────────────────────────────────────────────────────────────┐
│         Shared Canvas Replay Engine (`webui/canvas-replay` TS pkg)           │
│  • ChunkLoader (HTTP GET / Range + LRU 256MB cache + WebWorker decoder)      │
│  • SessionGridStore (O(log K) keyframe seek + sparse row-delta apply <16ms)  │
│  • LayoutEngine (MilestoneCluster | HostGrid | HierarchyTree | Spiral)       │
│  • TimelineClock & ChoreographyEngine (analytical speed integral + flight)   │
│  • WebGL2 Multi-LOD Renderer (Close glyph atlas / Med raster / Far heat)     │
│  • HUD: Scrubber + Speed Controls + Captions + Provenance Inspector Drawer   │
└───────────┬──────────────────────────┬───────────────────────────┬───────────┘
            ▼                          ▼                           ▼
┌───────────────────────┐  ┌───────────────────────┐  ┌────────────────────────┐
│ Static Show HN Embed  │  │ Agent Harbor WebUI    │  │ Deterministic 4K60     │
│ docs.agent-harbor.com │  │ /replay/canvas route  │  │ Video Exporter         │
│ Zero-backend bundle   │  │ + REST bundle API     │  │ CDP step -> ffmpeg     │
└───────────────────────┘  └───────────────────────┘  └────────────────────────┘
```

### Workspace Placement & Crate / Package Ownership

| Component                                            | Location                                                              | Responsibility                                                                                                                                                                                             |
| ---------------------------------------------------- | --------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Rust indexer, binary codec, redactor, bundle builder | `crates/ah-canvas-replay/`                                            | Ingest `.ahr` streams via `ah-recorder`, run `vt100` keyframe/delta indexing, redaction, clock-skew normalization, `.ahrc` packing, and choreography schema validation.                                    |
| CLI subcommands & exporter driver                    | `crates/ah-cli/src/replay_canvas.rs` (wired under `ah replay canvas`) | `build`, `serve`, `validate`, `export` subcommands; headless Chromium stepping coordinator + `ffmpeg` pipe.                                                                                                |
| REST API for WebUI replay bundles                    | `crates/ah-rest-server/src/handlers/canvas_replay.rs`                 | `GET /api/v1/replay/canvas/{bundle_id}/manifest`, chunk/range serving, and on-demand campaign bundle indexing.                                                                                             |
| Shared TS canvas engine & static embed               | `webui/canvas-replay/` (`@agent-harbor/canvas-replay`)                | Zero-backend engine: binary `AHCF` decoder, spatial layouts, WebGL2 + Canvas2D multi-LOD renderer, choreography evaluator, SolidJS UI & `<ah-canvas-replay>` custom element, standalone Vite static build. |
| WebUI integrated route                               | `webui/app/src/routes/(app)/replay/canvas.tsx`                        | Authenticated Agent Harbor WebUI page mounting `@agent-harbor/canvas-replay` against daemon endpoints with deep links to `/tasks/{session_id}`.                                                            |

---

## 4. Data Model & Multi-`.ahr` Bundle Format

### 4.1 Source `.ahr` Ingestion Rules

The indexer reads recordings produced by `crates/ah-recorder`:

- **Split session directories (`{recordings_dir}/{session_id}/`):** Reads PTY stream (`REC_DATA`, `REC_RESIZE`) from `recording.ahr` and structured `SessionEvent` (`REC_AGENT_EVENT`, `REC_SNAPSHOT`) from `events.ahr`, fusing them by `(ts_ns, anchor_byte)` per `specs/AHR-Event-Fusion.md`.
- **Single-file `.ahr` archives:** Reads all record classes from the single `AHRC` block stream.
- **At-rest sealed recordings (`AHRE` v1):** Detects the 5-byte `b"AHRE" || 1u8` header via `ah_recorder::recording_seal::is_sealed` and unseals in memory when a recipient keypair is supplied (`--key-file` / keychain unlock); fails closed with an actionable error if an `AHRE` file is passed without credentials.
- **Metadata enrichment:** Accepts an optional `fleet-sessions.json` sidecar (exported from SQLite `recordings_index` / campaign metadata) supplying `host`, `agent`, `role`, `milestone`, `parent_session_id`, `repo`, and `commits[]` when those fields are not present inside `SessionStarted` / `FleetHost` `RecAgentEvent` records.

### 4.2 Cross-Host Clock-Skew Normalization

Multi-host fleet sessions record `RecHeader.ts_ns` from each host's local `CLOCK_REALTIME`. Uncorrected skew of even 2–5 seconds breaks parent→child spawn visuals (a child pane appearing before its parent spawns it) and milestone causality.

Normalization runs in three deterministic priority tiers:

1. **Explicit host offset table (`--clock-skew-map`):** Operator-measured NTP/Chrony offsets per `host` (`clock_skew_ms`).
2. **Causal constraint solver:** For every parent→child pair `(P, C)` where `P` emits a `SubAgent` / `Delegation` event at `t_spawn` and `C` starts at `t_child_start`, enforces `t_child_start + skew(host_C) >= t_spawn + skew(host_P)` by computing minimal L1 per-host offsets (`skew(anchor_host) = 0`, where `anchor_host` is the root manager's host) via Bellman-Ford / difference constraints.
3. **Fallback:** `clock_skew_ms = 0` when hosts are already causally consistent.

All normalized timestamps are stored as integer milliseconds (`started_at_ms`, `ended_at_ms`), while raw values and applied `clock_skew_ms` are retained in `replay-manifest.json` for auditability.

### 4.3 `replay-manifest.json` Schema (v1)

```json
{
  "schema_version": 1,
  "bundle_id": "grip-autonomous-build-2026-12",
  "title": "GRIP Single-Prompt Autonomous Build",
  "created_at": "2026-12-15T23:00:00Z",
  "time_range": {
    "start_ms": 1797300000000,
    "end_ms": 1797314400000,
    "duration_ms": 14400000
  },
  "container": {
    "mode": "directory",
    "compression": "zstd",
    "chunk_duration_ms": 30000
  },
  "redaction": {
    "applied": true,
    "rules_sha256": "e3b0c442...",
    "counts": { "api_keys": 14, "hostnames": 6, "home_paths": 312 }
  },
  "hosts": [
    { "id": "fleet-01", "label": "builder-eu-1", "clock_skew_ms": 0 },
    { "id": "fleet-02", "label": "builder-eu-2", "clock_skew_ms": -420 }
  ],
  "milestones": [
    {
      "id": "M0",
      "title": "Core Runtime & F* Spec",
      "color": "#3B82F6",
      "start_ms": 1797300000000,
      "end_ms": 1797303600000
    }
  ],
  "dead_air_spans": [
    { "start_ms": 1797301200000, "end_ms": 1797301500000, "suggested_speed": 200 }
  ],
  "bookmarks": [
    {
      "id": "bm-ah-recovery-1",
      "ts_ms": 1797304123450,
      "session_id": "sess-impl-042",
      "title": "Anti-Halting deadlock recovery",
      "category": "anti_halting"
    }
  ],
  "sessions": [
    {
      "session_id": "sess-impl-042",
      "parent_session_id": "sess-coord-003",
      "host": "fleet-02",
      "agent": "claude-code",
      "role": "impl",
      "milestone": "M2",
      "repo": "github.com/agent-harbor/grip",
      "started_at_ms": 1797302100000,
      "ended_at_ms": 1797305900000,
      "raw_started_at_ms": 1797302100420,
      "raw_ended_at_ms": 1797305900420,
      "initial_cols": 120,
      "initial_rows": 36,
      "exit_status": "completed",
      "source_ahr": {
        "filename": "sess-impl-042.ahr",
        "sha256": "9f86d081...",
        "download_url": null
      },
      "commits": [
        {
          "sha": "a1b2c3d4e5f6789012345678901234567890abcd",
          "short_sha": "a1b2c3d",
          "branch": "agents/m2-pulse",
          "message_summary": "Verify Pulse state invariant under concurrent IO",
          "ts_ms": 1797305412000
        }
      ],
      "events": [
        {
          "ts_ms": 1797304123450,
          "kind": "anti_halting_recovery",
          "label": "Deadlock detected → auto-resumed worker",
          "severity": "warning",
          "anchor_byte": 184320
        },
        {
          "ts_ms": 1797305400000,
          "kind": "test_pass",
          "label": "cargo test --workspace (142 passed)",
          "severity": "success",
          "anchor_byte": 241900
        }
      ],
      "throughput_series": {
        "bucket_ms": 250,
        "chunk_ref": "chunks/throughput/sess-impl-042.bin"
      },
      "frame_chunks": [
        {
          "chunk_id": "sess-impl-042_0000",
          "path": "chunks/frames/sess-impl-042_0000.ahcf",
          "container_offset": 0,
          "container_length": 48120,
          "start_ms": 1797302100000,
          "end_ms": 1797302130000,
          "keyframe_count": 15,
          "sha256": "4b227777..."
        }
      ]
    }
  ]
}
```

### 4.4 Binary Frame Chunk Format (`AHCF` v1)

To guarantee `< 16 ms` seeking across 200+ sessions without running a VT100 parser in JavaScript, each session's timeline is partitioned into time-bounded binary chunks (default `30 s` of active session time, compressed with zstd or deflate/gzip so browsers can decode either natively via `DecompressionStream` or a tiny WASM zstd decoder).

```text
AHCF Chunk Layout (little-endian, uncompressed inner payload):
┌──────────────────────────────────────────────────────────────────────────┐
│ Header (32 bytes)                                                        │
│   magic: [u8; 4] = b"AHCF"                                               │
│   version: u16 = 1                                                       │
│   flags: u16 (bit 0 = has_med_lod_raster, bit 1 = utf8_grapheme_pool)    │
│   base_ts_ms: u64                                                        │
│   keyframe_count: u32                                                    │
│   delta_count: u32                                                       │
│   index_table_offset: u32                                                │
│   grapheme_pool_offset: u32                                              │
├──────────────────────────────────────────────────────────────────────────┤
│ Keyframe Offset Table (keyframe_count × 12 bytes)                        │
│   [ { rel_ts_ms: u32, payload_offset: u32, first_delta_idx: u32 } ... ]  │
├──────────────────────────────────────────────────────────────────────────┤
│ Frame Stream (Keyframes + Sparse Row Deltas)                             │
│   Keyframe Frame:                                                        │
│     kind: u8 = 0x01                                                      │
│     rel_ts_ms: u32, cols: u16, rows: u16                                 │
│     cursor_col: u16, cursor_row: u16, cursor_flags: u8, mode_flags: u8   │
│     rle_cell_stream: Run-Length Encoded packed cells (12 B/cell raw)     │
│       PackedCell {                                                       │
│         codepoint_or_pool_id: u32,  // bit 31=1 => index into UTF-8 pool │
│         fg_rgba: u32,               // 0xAABBGGRR (alpha=0 => theme fg)  │
│         bg_rgba: u32,               // 0xAABBGGRR (alpha=0 => theme bg)  │
│         attrs: u8                   // bold|dim|italic|ul|inv|wide|cont  │
│       } (stored planar: codepoints, fg, bg, attrs for high compression)  │
│     med_lod_raster: Optional (cols/2 × rows) packed 4-bit coverage +     │
│       dominant RGB565 per 2-cell block (~1.8 KB uncompressed per frame)  │
│                                                                          │
│   Sparse Delta Frame:                                                    │
│     kind: u8 = 0x02                                                      │
│     rel_ts_ms: u32, cursor_col: u16, cursor_row: u16, cursor_flags: u8   │
│     scroll_up_lines: u16            // fast shift of existing rows       │
│     dirty_row_count: u16                                                 │
│     For each dirty row:                                                  │
│       row_idx: u16, span_count: u16                                      │
│       For each changed cell span:                                        │
│         start_col: u16, len: u16, planar packed cells                    │
├──────────────────────────────────────────────────────────────────────────┤
│ UTF-8 Grapheme Pool (multi-codepoint emoji / combining clusters)         │
│   count: u32, [ { byte_len: u16, utf8_bytes: [u8; byte_len] } ... ]      │
└──────────────────────────────────────────────────────────────────────────┘
```

**Why planar RLE + sparse row deltas:** Real agent terminal screens are 60–85% uniform background spaces and default foreground colors, and typical incremental output (streaming tokens, progress spinners, compiler lines) mutates 1–3 rows or scrolls up by 1 line. Storing `codepoints`, `fg`, `bg`, and `attrs` in planar runs before zstd/deflate compression typically yields `15×–40×` compression (`~1.5–4 KB` per keyframe, `~150–600 B` per delta), allowing a full 4-hour, 200-session fleet build to fit cleanly in `~80–250 MB` total static assets while only fetching `~2–8 MB` for the active playback window.

### 4.5 Single-File `.ahrc` Portable Container Format

When `--bundle-mode single-file` is used, all assets (`replay-manifest.json`, throughput series, and `AHCF` chunks) are packed into a single `.ahrc` file designed for direct **HTTP `Range` streaming**:

```text
┌──────────────────────────────────────────────────────────────────────────┐
│ Header (24 bytes): magic="AHCR", version=1u16, flags=0u16,               │
│                    toc_offset: u64, toc_length: u64                      │
├──────────────────────────────────────────────────────────────────────────┤
│ Contiguous compressed chunk blobs (aligned to 4 KiB boundaries)          │
├──────────────────────────────────────────────────────────────────────────┤
│ Trailer TOC (JSON, gzip-compressed or raw):                              │
│   manifest_offset, manifest_length, and entry map of all chunks          │
└──────────────────────────────────────────────────────────────────────────┘
```

A browser loads a `.ahrc` bundle over static HTTP in **two** initial `Range` requests: `Range: bytes=0-23` (header) → `Range: bytes=<toc_offset>-<end>` (TOC + manifest), then fetches only the byte ranges of active chunks on demand.

### 4.6 Seek Algorithm & `< 16 ms` Latency Budget

Given a global seek target `t_replay_ms`:

1. **Active session lookup:** Query an interval tree (or sorted `[started_at_ms, ended_at_ms + linger_ms]` list) for the set `A` of sessions visible at `t_replay_ms` (`|A| <= 250`).
2. **LOD-aware work skipping:**
   - Sessions in **Far LOD** only read their in-memory `throughput_series` bucket (`O(1)` array index — `< 0.001 ms` per session).
   - Sessions in **Medium LOD** decode only the nearest keyframe's `med_lod_raster` (or apply dirty row strips) — skipping full glyph unpacking.
   - Sessions in **Close LOD** (typically `1–24` visible panes in the frustum at `>= 240 px` wide) perform binary search on `Keyframe Offset Table` (`O(log K)`), unpack the keyframe into a reusable `Uint32Array` backing grid, and apply sparse row deltas up to `t_replay_ms`.
3. **Budget:** Decoding 24 Close-LOD keyframes + deltas in JS/WASM takes `~2.5–6 ms`; updating 200 Medium/Far LOD sessions takes `< 1.5 ms`; total seek budget stays well under `16 ms` even on random timeline scrubs across 250 active sessions.

---

## 5. Infinite 2D Canvas, Spatial Layouts & Multi-LOD Renderer

### 5.1 Coordinate System & Camera Model

- **World space:** Unbounded 2D Cartesian plane `(x, y)` in logical pixels where a canonical `120×36` terminal pane occupies `720 × 480` world units (scaled proportionally for differing `cols × rows`, plus a `28`-unit header chrome strip).
- **Camera state:** `{ cx, cy, zoom }` where `zoom ∈ [0.05, 4.0]`. Screen transform:
  `screen_x = (world_x - cx) * zoom + viewport_w / 2`
  `screen_y = (world_y - cy) * zoom + viewport_h / 2`
- **Zoom-to-pointer:** Preserves the world point under `(pointer_x, pointer_y)` across zoom updates.
- **Smooth flight interpolation:** Camera transitions between keyframes or click-to-follow targets use van Wijk & Nuij's optimal logarithmic zoom-and-pan curve (zooming out slightly on long pans so the user retains spatial context across the fleet, then smoothly diving into the target pane).

### 5.2 Dynamic Session Lifecycle Curves

Every session `s` has deterministic lifecycle parameters at `(t_replay_ms, render_dt_s)`:

- **Before start (`t < started_at_ms`):** Not rendered; excluded from hit-testing.
- **Pop-in (`0 <= elapsed_enter_s <= 0.25`):**
  - `scale = 0.85 + 0.15 * spring_out_back(u)` (critically damped, zero overshoot > 1.02)
  - `opacity = smoothstep(0, 1, u)`
  - In export mode and choreography mode, `elapsed_enter_s` is computed deterministically from `(t_replay_ms - started_at_ms) / current_speed_clamped` (or directly in presentation seconds) so stepping to frame `i` in any order yields the exact same scale/opacity.
- **Active (`started_at_ms <= t <= ended_at_ms`):** `scale = 1.0`, `opacity = 1.0`.
- **Linger (`ended_at_ms < t <= ended_at_ms + linger_ms`):** Pane freezes on its final terminal frame with status rim transitioning to `completed` (slate) or `error` (rose).
- **Collapse / Fade-out (`t > ended_at_ms + linger_ms`):**
  - Mode `fade` (default): `opacity` eases `1.0 → 0.0`, `scale` eases `1.0 → 0.90` over `0.30 s` presentation time, then unmounted from active draw list.
  - Mode `tombstone`: Collapses to a subtle `0.22` opacity dimmed card with milestone badge and commit checkmark so long-horizon fleet history remains visible as an ambient constellation.

### 5.3 Deterministic Non-Overlapping Spatial Layouts

All four layouts take `(sessions, milestones, hosts, options)` and output `Map<SessionId, { x, y, w, h, cluster_id, parent_edge? }>` with guaranteed `0` pairwise bounding-box intersections (verified by sweep-line overlap assertion in tests):

| Layout Mode         | Packing Strategy                                                                                                                                                                                                                                          | Visual Overlays                                                                                                              |
| ------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------- |
| `milestone_cluster` | Partitions sessions by `milestone`, packs each cluster's panes via deterministic shelf/skyline bin packing sorted by `(started_at_ms, session_id)`, then arranges milestone bounding boxes on a balanced meta-grid with `180`-unit inter-cluster margins. | Translucent rounded cluster halo tinted with `milestone.color`, floating milestone title + completion progress bar.          |
| `host_grid`         | Assigns each `host` a horizontal swimlane (or 2D grid cell when `hosts > 8`) and packs sessions left-to-right in chronological `started_at_ms` order into non-overlapping tracks.                                                                         | Host header rail showing machine name, active concurrency count, and aggregate byte rate.                                    |
| `hierarchy_tree`    | Builds forest from `parent_session_id` (roots ordered by `started_at_ms`); computes bottom-up subtree bounding widths (Reingold-Tilford style adapted for variable-sized pane rectangles) with non-overlapping sibling spacing.                           | Curved cubic Bézier spawn edges from parent bottom-center to child top-center, animated pulse along edge when child pops in. |
| `timeline_spiral`   | Sorts all sessions by `(started_at_ms, session_id)` and places each pane at the closest unoccupied position along an Archimedean spiral from `(0, 0)` using spatial hash collision checks (`40`-unit gutter).                                             | Subtle radial time-ring contours marking elapsed hours.                                                                      |

### 5.4 Three-Tier Multi-LOD WebGL2 Rendering Pipeline

The WebGL2 renderer executes four instanced passes per frame, minimizing state changes and draw calls (typically `< 12` draw calls total for `250` panes at 4K):

1. **Pass 1 — Background, Cluster Halos & Hierarchy Edges:**
   - Draws subtle dot-grid canvas backdrop (fade-attenuated by zoom), milestone cluster halos (instanced rounded-rect SDF quads), and hierarchy Bézier edges (instanced tessellated strips).
2. **Pass 2 — Far LOD Heat Tiles (`w_px < 60 px`):**
   - Single instanced draw call for all Far-LOD panes. Each instance receives `(x, y, w, h, lifecycle_alpha, status_color, normalized_throughput, pulse_phase)`. Fragment shader renders a crisp rounded heat-tile with inner activity glow proportional to `log2(1 + bytes_per_sec) / 18` and semantic border tint.
3. **Pass 3 — Medium LOD Mini-Terminal Rasters (`60 px <= w_px < 240 px`):**
   - Packs active Medium-LOD panes' `med_lod_raster` strips into a dynamic WebGL2 `TEXTURE_2D_ARRAY` or 2048×2048 atlas (updating only dirty pane slots via `texSubImage2D`).
   - Single instanced draw call renders pane body, crisp mini-line syntax bars, header bar, live PTY activity pulse strip, and 3 px semantic status rim (including crimson→emerald animated gradient during `anti_halting_recovery` events).
4. **Pass 4 — Close LOD Full Glyph Grid (`w_px >= 240 px`):**
   - Uses a pre-rasterized HiDPI monospace glyph atlas (`JetBrains Mono` / `Geist Mono` / `SpaceMono`, ASCII + Latin-1 + Box Drawing + Block Elements baked at startup at `2×` DPR, with an on-demand LRU dynamic page for rare Unicode/emoji).
   - Renders:
     1. Pane frame, drop shadow, status rim, and header chrome (`session · host · role · milestone · status badge`).
     2. Per-cell background quads (instanced, skipping cells matching default pane background).
     3. Per-cell foreground glyphs (instanced, reading `(grid_col, grid_row, glyph_uv, fg_rgba, attr_flags)` from a streaming vertex buffer updated only for dirty visible Close-LOD panes).
     4. Cursor quad (block / beam / underline) and active highlight/selection overlay.

#### LOD Hysteresis

To prevent jitter when hovering near a threshold:

- `Far → Medium` triggers at `w_px >= 64 px`; `Medium → Far` triggers at `w_px <= 56 px`.
- `Medium → Close` triggers at `w_px >= 256 px`; `Close → Medium` triggers at `w_px <= 224 px`.

#### GPU & Memory Budget at 4K (250 Active Panes)

- At `w_px >= 240 px` on a `3840 × 2160` viewport, at most `~16 × 10 = 160` panes could theoretically fit at once, and in typical overview/close-up compositions only `1–35` panes occupy Close LOD simultaneously.
- Worst-case Close-LOD glyph instances in frustum: `~120,000` visible non-space glyphs × `24 B/instance` = `2.88 MB` vertex buffer (< `3 ms` GPU draw time on integrated GPUs and `< 0.8 ms` on discrete GPUs).
- Canvas2D fallback implements the identical 3-tier LOD selection using cached `OffscreenCanvas` bitmaps for Close/Medium panes and direct rect fills for Far tiles.

---

## 6. Time-Warping, Choreography DSL & Provenance Inspector

### 6.1 Global Timeline Clock & Speed Controls

- **Interactive mode:** Advances `t_replay_ms += frame_dt_ms * effective_speed`, where `effective_speed` is the user-selected multiplier (`0.25×`, `1×`, `5×`, `25×`, `100×`, `300×`, or continuous slider) overridden by `dead_air_span.suggested_speed` when "Auto-compress dead air" is active.
- **Clamping & looping:** Clamps at `[start_ms, end_ms]` (or loops when `--loop` / embed loop flag is enabled).

### 6.2 Choreography DSL (`choreography.json` / `.yaml`, Schema v1)

Choreography scripts separate **presentation time** (`video_t_s`, wall-clock seconds in the finished video or guided tour) from **replay world time** (`t_replay_ms`, synchronized fleet wall-clock time).

```yaml
schema_version: 1
title: 'GRIP Autonomous Build — 90s Launch Cut'
duration_s: 90.0
fps: 60
initial_layout: milestone_cluster
ended_mode: tombstone
linger_presentation_s: 2.5

# Monotonic time-warp speed segments: replay_t(v) = start_replay_ms + ∫_0^v speed(u) * 1000 du
start_replay_ms: 1797300000000
time_warp:
  - at_s: 0.0
    speed: 25.0
    ease: linear
  - at_s: 6.0
    speed: 150.0
    ease: ease_in_out_cubic
  - at_s: 28.0
    speed: 150.0
    ease: linear
  - at_s: 31.0
    speed: 1.0
    ease: ease_in_out_expo # smooth deceleration into Anti-Halting recovery
  - at_s: 43.0
    speed: 1.0
    ease: linear
  - at_s: 46.0
    speed: 200.0
    ease: ease_in_out_expo # rocket back out through parallel build surge
  - at_s: 90.0
    speed: 100.0
    ease: ease_in_out_cubic

# Optional exact anchor overrides: solver adjusts segment speed scale within
# [prev_anchor, anchor] so a dramatic moment lands on an exact video second.
time_anchors:
  - at_s: 34.0
    replay_ms: 1797304123450 # exact timestamp of Anti-Halting deadlock recovery

camera:
  - at_s: 0.0
    target: { kind: fit_all, padding: 120 }
    ease: ease_in_out_cubic
  - at_s: 12.0
    target: { kind: fit_milestone, milestone: 'M1', padding: 80 }
    ease: ease_in_out_cubic
  - at_s: 30.5
    target: { kind: focus_session, session_id: 'sess-impl-042', zoom: 1.45 }
    spotlight_dim: 0.25 # dim background panes during close-up
    ease: ease_in_out_cubic
  - at_s: 44.0
    target: { kind: fit_active, padding: 140 }
    spotlight_dim: 1.0
    ease: ease_in_out_cubic

captions:
  - start_s: 1.0
    end_s: 9.0
    badge: 'M0 · BOOTSTRAP'
    title: 'One Prompt → 184 Autonomous Sessions'
    subtitle: 'Fleet hosts spinning up parallel Rust + F*/Pulse workers'
  - start_s: 31.5
    end_s: 42.5
    badge: 'ANTI-HALTING'
    title: 'Deadlock Caught & Recovered Automatically'
    subtitle: 'sess-impl-042 · builder-eu-2 · 1× real-time'

hud:
  show_clock: true
  show_speed_badge: true
  show_fleet_counters: true
  show_scrubber: false # hidden in cinematic export mode by default
```

#### Exact Monotonic Time-Warp Math

For each segment `[t_k, t_{k+1}]` with start speed `s_0 > 0`, end speed `s_1 > 0`, and easing `E(u) ∈ [0, 1]` where `u = (t - t_k) / (t_{k+1} - t_k)`:

- Instantaneous speed: `S(t) = s_0 + (s_1 - s_0) * E(u)` (strictly `> 0`, guaranteeing monotonic replay progression).
- Cumulative replay delta over `[t_k, t]`: computed analytically (for `linear`, `smoothstep`, `ease_in_out_cubic`) or via 64-point Gauss-Legendre quadrature (exact to `< 10^{-12}` for `ease_in_out_expo`), pre-tabulated at segment endpoints so evaluating `replay_ms(video_t_s)` is `O(log M)` and **100% deterministic** regardless of whether frames are rendered sequentially or scrubbed randomly.
- When `time_anchors[]` are provided, the validator checks that anchor `replay_ms` values are strictly increasing and scales the intervening segment speeds by a constant factor `α` (clamped with a validation error if `α <= 0` or exceeds `5000×`) so every dramatic event hits its exact presentation second down to the millisecond.

### 6.3 Verifiable Provenance Inspector Drawer

When an operator or Show HN reader clicks any pane (or presses `i` on a locked pane), a slide-over drawer opens on the right edge without unmounting the canvas:

| Section                          | Fields & Interactions                                                                                                                                                                                                                                                                                      |
| -------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Session Identity**             | `session_id`, `role` badge, `agent`, `host`, `milestone`, `repo`, `exit_status`, clickable `parent_session_id` and child session pills (clicking flies camera to that pane).                                                                                                                               |
| **Synchronized Timing**          | Normalized `started_at_ms` → `ended_at_ms`, duration, and raw timestamp + `clock_skew_ms` disclosure tooltip.                                                                                                                                                                                              |
| **Commits Landed**               | List of `commits[]` (`short_sha`, message, `ts_ms`; clicking seeks to commit time; copy full SHA; external commit link if `repo` URL configured).                                                                                                                                                          |
| **Correlated Events**            | Chronological list of `events[]` (Inbox decisions, Anti-Halting recoveries, test passes/failures, snapshots, errors); clicking any row seeks `t_replay_ms` directly to that event.                                                                                                                         |
| **Terminal Text & Verification** | One-click **Copy visible terminal text** (extracted directly from the decoded cell grid at `t_replay_ms`), `source_ahr.sha256` badge, redaction audit summary (`redaction.counts`), and **Download raw `.ahr`** (if hosted) or **Open in Task Details** (`/tasks/{session_id}` inside Agent Harbor WebUI). |

---

## 7. Dual Delivery Targets & CLI Surface

### 7.1 Zero-Backend Static Web Embed & Agent Harbor WebUI Route

- **Package:** `webui/canvas-replay/` (`@agent-harbor/canvas-replay`), built with SolidJS + Vite + TypeScript strict mode (matching `webui/app`).
- **Static embed entrypoints:**
  1. Standalone static site (`dist/static/index.html` + hashed JS/CSS + font atlas assets) accepting `?manifest=...&choreography=...` and URL hash state `#t=<ms>&session=<id>&layout=<mode>&zoom=<z>&x=<x>&y=<y>`.
  2. Custom element / JS mount API:
     ```ts
     import { mountCanvasReplay } from '@agent-harbor/canvas-replay';
     const handle = mountCanvasReplay(containerEl, {
       manifestUrl: '/replays/grip-build/replay-manifest.json',
       choreographyUrl: '/replays/grip-build/launch-tour.json',
       autoplay: false,
       allowDownloadAhr: true,
     });
     ```
- **Progressive loading & LRU memory cap:**
  - Startup fetches only `replay-manifest.json` + compact `throughput_series` (~200 KB for 250 sessions) so Far-LOD constellation renders immediately (`< 1.5 s` first paint).
  - Active Close/Medium panes request only the `AHCF` chunk covering `[t_replay_ms, t_replay_ms + prefetch_window_ms]` via a WebWorker pool (`4` concurrent workers) and cache decoded chunks in a bounded LRU (default `256 MB`, evicting chunks furthest from `t_replay_ms`).
- **WebUI route:** `webui/app/src/routes/(app)/replay/canvas.tsx` dynamically imports `@agent-harbor/canvas-replay` inside `onMount` (SSR-safe) and adds a "Replay in Canvas" action on Fleet Campaign and Multi-Session views, backed by:
  - `GET /api/v1/replay/canvas/{bundle_id}/manifest`
  - `GET /api/v1/replay/canvas/{bundle_id}/chunks/{*path}` (supporting `Range` headers and `Cache-Control: immutable`)
  - `POST /api/v1/replay/canvas/build` (asynchronous job indexing selected session IDs / campaign ID from local `{recordings_dir}`).
  - **Who reads a bundle** (approval: pending): its status, manifest and chunks are served only to
    the caller that built it, and only while that caller may address every session the bundle
    includes, by the rule of the session routes (`/api/v1/sessions/{id}/...`): the selected team for
    a team's session, organization authority for an organization-level one. The rule is asked at
    every read, so a right lost after the build, or a deleted session, closes the bundle. A bundle
    whose record names no builder or no sessions, as one written before builders were recorded, is
    read by nobody. On a multi-tenant server a caller that names no user (an SDK token) reads no
    bundle. Every refusal is the `404 Not Found` an unknown bundle gets.
  - **What a build takes** (approval: pending): only sessions its caller may address by that same
    rule. A named session the caller may not address is answered as an unknown session; with no
    session named, the build takes those the caller may address. A bundle id is built once: a second
    build of an id is `409 Conflict`, so no build writes into, or is served from, an earlier one.

### 7.2 CLI Surface (`ah replay canvas`)

```text
ah replay canvas build [OPTIONS] --out <DIR_OR_AHRC> <INPUTS...>
  --sessions-meta <PATH>       Optional fleet-sessions.json sidecar metadata
  --bundle-mode <dir|ahrc>     Static directory (default) or single-file .ahrc
  --keyframe-ms <MS>           Keyframe time interval (default: 2000)
  --keyframe-bytes <BYTES>     Keyframe PTY byte interval (default: 65536)
  --frame-quantum-ms <MS>      Delta coalescing quantum (default: 16)
  --chunk-duration-ms <MS>     Binary chunk span (default: 30000)
  --redact <PATH|default|none> Secret/hostname redaction config (default: default)
  --clock-skew-map <PATH>      Optional explicit host->ms clock-skew JSON
  --key-file <PATH>            Recipient private key for AHRE-sealed recordings
  --jobs <N>                   Parallel indexing worker threads (default: num_cpus)

ah replay canvas validate --bundle <DIR_OR_AHRC> [--choreography <PATH>]

ah replay canvas serve --bundle <DIR_OR_AHRC> [--choreography <PATH>] [--port 4173] [--open]

ah replay canvas export [OPTIONS] --bundle <DIR_OR_AHRC> --choreography <PATH> --out <VIDEO>
  --export-4k60                Shorthand for --width 3840 --height 2160 --fps 60
  --width <PX>                 Output width (default: 1920)
  --height <PX>                Output height (default: 1080)
  --fps <N>                    Output frame rate (default: 60)
  --dpr <F>                    Device pixel ratio (default: 1.0; use 1.0 at native 3840x2160)
  --codec <h264|hevc|prores|raw> Video codec (default: h264)
  --crf <N>                    FFmpeg CRF quality (default: 14)
  --pix-fmt <FMT>              FFmpeg pixel format (default: yuv420p)
  --start-s <F>                Optional render start second (for partial previews)
  --end-s <F>                  Optional render end second
  --verify-determinism         Render twice (or compare checksums) and fail on mismatch
  --frame-hashes-out <PATH>    Write per-frame SHA-256 manifest for regression checks
```

### 7.3 Deterministic 4K60 Headless Export Protocol

To guarantee **zero dropped frames, zero clock jitter, and bit-identical 4K60 renders**:

1. `ah replay canvas export` starts an ephemeral loopback static server serving the static `@agent-harbor/canvas-replay` bundle, the replay bundle, and the validated `choreography.json`.
2. Launches headless Chromium (via Playwright / Chrome DevTools Protocol) with deterministic flags (`--disable-gpu-vsync`, `--run-all-compositor-stages-before-draw`, fixed viewport `width × height`, fixed `deviceScaleFactor`, deterministic software/ANGLE or pinned hardware WebGL backend, locale `en-US`, timezone `UTC`) opening `http://127.0.0.1:<port>/?exportMode=1&manifest=...&choreography=...`.
3. In `?exportMode=1`:
   - `requestAnimationFrame` auto-looping and wall-clock `performance.now()` animations are disabled.
   - Font atlas loading completes before signaling `window.__AH_REPLAY_READY__ = true`.
   - For each frame `i = 0 .. total_frames - 1`:
     - Driver calls `await page.evaluate(([idx, t]) => window.__AH_REPLAY_STEP__(idx, t), [i, i / fps])`.
     - Inside `__AH_REPLAY_STEP__`, the engine synchronously resolves all needed `AHCF` chunks, seeks every visible pane to `replay_ms(i / fps)`, computes deterministic spring/pulse/cursor/caption state at exact `t = i / fps`, executes all WebGL2 passes, calls `gl.finish()`, and resolves with `{ replayMs, activePanes, frameSha256 }`.
     - Driver captures the raw framebuffer (`Page.captureScreenshot` PNG or direct `readPixels` RGBA buffer over CDP/shared memory) and writes the raw frame directly into `ffmpeg`'s stdin pipe (`-f rawvideo -pix_fmt rgba -s 3840x2160 -r 60 -i pipe:0 -c:v libx264 -crf 14 -preset slow -pix_fmt yuv420p -movflags +faststart <out>`).
4. Progress telemetry (frame index, FPS, ETA, memory RSS) is printed to `stderr`; on completion, `ffmpeg` finalizes the MP4/MKV container and `--frame-hashes-out` (if set) records the SHA-256 of every rendered frame.

---

## 8. Testing & Verification Plan

Verification follows Agent Harbor's two-tier discipline (lowest-layer pure unit tests + highest-layer real-bundle E2E, visual regression, and performance benchmarks):

1. **Multi-`.ahr` Indexing & Keyframe Seeking (`crates/ah-canvas-replay`):**
   - `test_ahcf_seek_matches_full_vt100_replay`: For real recorded Claude/Codex `.ahr` fixtures (including alternate screen, 24-bit SGR colors, `\r` overwrites, wide Unicode characters, and mid-session `RecResize`), asserts that seeking via `AHCF` keyframes + sparse deltas at 50 arbitrary timestamps produces a cell grid **100% identical** to replaying the raw `.ahr` from byte 0 into `vt100::Parser`.
   - `test_ahrc_single_file_range_roundtrip`: Verifies `AHCR` container TOC + HTTP `Range`-style byte-slice reads match unpacked directory chunks bit-for-bit.
   - `test_clock_skew_normalization_preserves_parent_child_causality`: Multi-host synthetic fleet with ±5 s host clock drift resolves to causally valid normalized timestamps with exact audit metadata.
   - `test_redaction_pass_is_deterministic_and_strips_canaries`: Verifies `ah-credentials` secret canaries, hostnames, and home paths are redacted consistently with identical bundle SHA-256 across repeated runs and zero source `.ahr` mutation.
2. **Spatial Layouts, Lifecycle & Choreography (`webui/canvas-replay` Vitest):**
   - `test_all_four_layouts_zero_overlap_250_sessions`: Asserts zero pairwise AABB intersections and identical coordinates across repeated runs for `milestone_cluster`, `host_grid`, `hierarchy_tree`, and `timeline_spiral` on a 250-session fixture.
   - `test_choreography_time_warp_strictly_monotonic_and_anchor_exact`: Asserts `replay_ms(v)` is strictly increasing, hits `time_anchors[]` within `< 1 ms`, and matches between sequential and random-access evaluation.
   - `test_lod_hysteresis_and_status_rim_states`: Asserts clean transitions across Close/Medium/Far boundaries without oscillation and exact semantic rim transitions for `running`, `awaiting_input`, `anti_halting_recovery`, `error`, and `completed`.
3. **200+ Session Stress & Performance Benchmark (Playwright / Chromium):**
   - `bench_canvas_200_panes_60fps_4k`: Generates a deterministic 220-session synthetic multi-`.ahr` bundle with high-rate streaming PTY output, drives a 10-second scripted pan/zoom sweep across Close, Medium, and Far LODs at 4K (`3840 × 2160`), and asserts p95 frame time `<= 16.67 ms` (`>= 60 fps`) and p95 random-scrub seek latency `< 16 ms`.
4. **Visual Regression Golden Snapshots (Playwright):**
   - `e2e_canvas_lod_visual_goldens`: Captures committed deterministic golden screenshots at Close LOD (`zoom = 1.5`), Medium LOD (`zoom = 0.25`), Far LOD (`zoom = 0.06`), Hierarchy Tree edges, and open Provenance Inspector Drawer.
5. **Deterministic 4K60 Export & Static Zero-Backend Embed (CLI + Playwright E2E):**
   - `e2e_static_embed_zero_backend_range_loading`: Serves a built `.ahrc` bundle and static widget from a plain static file server with zero Agent Harbor API backend; verifies first paint, scrubbing, click-to-follow, Provenance Inspector terminal text copy, and URL hash restore.
   - `e2e_export_4k60_deterministic_frame_hashes`: Runs `ah replay canvas export --export-4k60` twice on a short 2-second (120-frame) choreographed fixture, asserts exact 120 frames via `ffprobe`, and asserts **100% identical per-frame SHA-256 hashes** between both runs.
